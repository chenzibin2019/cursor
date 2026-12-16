//! Exact synthesis on the A-B rules (design.md, section 5): the fallback for rule sets whose
//! stringent rules are cyclic.
//!
//! An order of the updates is safe iff it satisfies the A-B rule `min pos(N) < max pos(P)` of
//! every clause. Deciding that is NP-complete in general, so the search is a lazy SMT solver: a
//! CDCL core (`crate::sat`) over the hub encoding, with acyclicity of the chosen edges as the
//! theory (`crate::acyclic`). Before it, the stringent graph is decomposed into strongly
//! connected components, which settles every rule that is not internal to one component, a
//! greedy order settles what it can, and the solver gets only the rules that the current
//! candidate order violates.
//!
//! [`AbSearch::Learn`] searches without the solver: the greedy order is Kahn's loop on the A-B
//! rules, and at each dead end the updates that wait only for each other (a knot of the waiting
//! graph) give a new A-B rule that every safe order satisfies. The loop restarts with it, until
//! an order comes out or a learnt rule has no `P` side, which proves that there is none.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fmt;

use crate::acyclic::Acyclic;
use crate::clause::{ClauseDb, UpdateId};
use crate::sat::{self, Outcome, Solver};
use crate::synth::{check_sequence, contradictory, CheckError, Levels};

/// Options of the exact search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AbOptions {
    /// Stop after this many solver conflicts in total; 0 means no limit. The bound is a count,
    /// not a time, so that the outcome does not depend on the machine. A conflict at decision
    /// level 0 completes a proof and is reported even when it is one beyond the limit.
    pub max_conflicts: u64,
    /// How an irreducible component is searched once its greedy order is stuck.
    pub search: AbSearch,
    /// With [`AbSearch::Learn`]: dead ends per component before the solver takes over from the
    /// last candidate order; 0 means no limit. A count, like `max_conflicts`.
    pub max_dead_ends: u64,
}

/// How [`synthesize_ab`] searches an irreducible component whose greedy order is stuck. Both
/// are exact and give the same verdicts; the orders found and the rules named can differ.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AbSearch {
    /// The CDCL solver with the acyclicity theory, on the rules the candidate order violates.
    #[default]
    Solver,
    /// Kahn's loop on the A-B rules, learning an A-B rule at every dead end (design.md, section
    /// 5, "The learn search"); the solver takes over only when `max_dead_ends` runs out.
    Learn,
}

/// Counters of one run of [`synthesize_ab`]. All are deterministic.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AbStats {
    /// Decomposition passes: the deepest nesting of components that had to be decomposed again
    /// (1 when one pass settles everything, 0 with decomposition off).
    pub rounds: u32,
    /// Irreducible cyclic components handed to the solver.
    pub components: u32,
    /// Updates in those components, summed.
    pub component_updates: u64,
    /// Rules in those components, summed.
    pub component_clauses: u64,
    /// Updates of the largest component (by rules; the first one on ties).
    pub largest_updates: u64,
    /// Rules of the largest component.
    pub largest_clauses: u64,
    /// Components whose heuristic initial order already satisfied all their rules.
    pub initial_order_valid: u32,
    /// Solver decisions.
    pub decisions: u64,
    /// Literals propagated by the solver.
    pub propagations: u64,
    /// Solver conflicts, Boolean and theory.
    pub conflicts: u64,
    /// Conflicts found by the cycle check.
    pub theory_conflicts: u64,
    /// Solver restarts.
    pub restarts: u64,
    /// Learnt clauses.
    pub learnt_clauses: u64,
    /// Learnt clauses deleted again.
    pub deleted_clauses: u64,
    /// Updates that occur in at least one rule that is not ignored.
    pub rule_updates: u64,
    /// Rules that are not ignored.
    pub rules: u64,
    /// Components on which the solver ran (the greedy order was not valid).
    pub solver_components: u32,
    /// Solver runs, summed over those components (one per lazy round).
    pub solver_rounds: u64,
    /// Rules handed to the solver, each counted once per component, summed.
    pub solver_rules: u64,
    /// Distinct updates of those rules, summed over components.
    pub solver_updates: u64,
    /// Rules settled by the decomposition: their updates lie in different components of the
    /// stringent graph, or peeling placed one of their updates first or last.
    pub settled_rules: u64,
    /// Candidate orders of all updates tried after the decomposition (see [`AbStats::graphs`]):
    /// the first one when an irreducible component is left, then one per dead end that is not
    /// the proof (learn search) and one per solver round that returns an order.
    pub candidates: u64,
    /// Components settled by the learn search after at least one dead end, without the solver.
    pub learn_components: u32,
    /// Dead ends of the greedy order in the learn search, summed over components.
    pub dead_ends: u64,
    /// Rules learnt at those dead ends.
    pub learnt_rules: u64,
    /// Updates in the `N` sides (the knots) of the learnt rules, summed.
    pub learnt_a_updates: u64,
    /// Updates in the `P` sides of the learnt rules, summed.
    pub learnt_b_updates: u64,
    /// Original rules behind the learn search's proof of no order (the premises of its learnt
    /// rules, unwound), before shrinking.
    pub proof_rules: u64,
    /// Components the learn search handed to the solver when `max_dead_ends` ran out.
    pub handoffs: u32,
}

impl AbStats {
    /// Dependency graphs on all updates explored before the order, or before the proof that
    /// there is none, for a rule set whose stringent graph is cyclic: the stringent graph;
    /// the decomposed graph, when the decomposition settled a rule (without it the two are the
    /// same graph); then each candidate order (`candidates`).
    pub fn graphs(&self) -> u64 {
        1 + u64::from(self.settled_rules > 0) + self.candidates
    }

    fn add(&mut self, c: &sat::Counters) {
        self.decisions += c.decisions;
        self.propagations += c.propagations;
        self.conflicts += c.conflicts;
        self.theory_conflicts += c.theory_conflicts;
        self.restarts += c.restarts;
        self.learnt_clauses += c.learnt_clauses;
        self.deleted_clauses += c.deleted_clauses;
    }
}

/// The result of [`synthesize_ab`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbOrder {
    /// The levels of the found order, as [`levels_from_order`] defines them. Every order that
    /// keeps the levels in sequence (any order inside a level) is safe.
    pub levels: Levels,
    /// Counters.
    pub stats: AbStats,
}

/// Why [`synthesize_ab`] returned no order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AbError {
    /// The clause has no positive or no negative literal (or none at all).
    Malformed {
        /// Clause index.
        clause: usize,
    },
    /// The clause names an update outside `0..num_updates`.
    UpdateOutOfRange {
        /// Clause index.
        clause: usize,
        /// The update.
        update: UpdateId,
    },
    /// No order of the updates satisfies all A-B rules.
    Unsatisfiable {
        /// Ascending indices into the database of rules that already have no order.
        clauses: Vec<usize>,
        /// Removing any one of `clauses` leaves a set that has an order.
        minimal: bool,
        /// Counters of the search that proved it (shrinking `clauses` is not counted).
        stats: Box<AbStats>,
    },
    /// The conflict budget ran out first.
    Budget {
        /// Counters up to that point.
        stats: Box<AbStats>,
    },
}

impl fmt::Display for AbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AbError::Malformed { clause } => {
                write!(f, "clause {clause} lacks a positive or a negative literal")
            }
            AbError::UpdateOutOfRange { clause, update } => {
                write!(
                    f,
                    "clause {clause} names update {update}, which does not exist"
                )
            }
            AbError::Unsatisfiable {
                clauses, minimal, ..
            } => {
                write!(
                    f,
                    "no order satisfies the A-B rules; {} {} rules already conflict:",
                    if *minimal {
                        "these"
                    } else {
                        "a non-minimal set of"
                    },
                    clauses.len()
                )?;
                for c in clauses {
                    write!(f, " {c}")?;
                }
                Ok(())
            }
            AbError::Budget { stats } => write!(
                f,
                "the conflict budget ran out after {} conflicts",
                stats.conflicts
            ),
        }
    }
}

impl std::error::Error for AbError {}

/// Internal settings of [`synthesize_ab`], for tests and measurements only. Every setting gives
/// the same verdicts; they change how the search gets there.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AbTuning {
    /// Decompose the stringent graph first; off hands the whole rule set to the solver.
    pub decompose: bool,
    /// Start from the greedy order (initial topological order and phases); off starts from the
    /// index order with every phase false.
    pub guided: bool,
    /// Leave out the hub of a clause with a single `N` or a single `P` update.
    pub collapse: bool,
    /// Encode a clause by its pairs (shared `u -> w` edges, no hub) when `|N| * |P|` is at most
    /// this; 0 leaves only `collapse`.
    pub pair_limit: u32,
    /// Theory propagation: nodes visited per side of its searches at most; 0 turns it off.
    pub prop_limit: u32,
    /// Lazy rules: hand the solver only rules that its candidate order violates; off hands it
    /// every rule of the component at once.
    pub lazy: bool,
    /// Violated rules added per lazy round (at least one).
    pub lazy_batch: u32,
    /// Solver: conflicts per unit of the Luby restart sequence.
    pub restart_unit: u64,
    /// Solver: conflicts before the first removal of learnt clauses.
    pub reduce_first: u64,
    /// Solver: growth of the interval between removals of learnt clauses.
    pub reduce_inc: u64,
    /// Solver: compact the clause arena after every removal that deleted something.
    pub compact_always: bool,
    /// Learn search: rank the updates first by the unsatisfied learnt rules they satisfy; off
    /// counts a learnt rule in the ranking like any other.
    pub learnt_first: bool,
}

impl Default for AbTuning {
    fn default() -> Self {
        let params = sat::Params::default();
        AbTuning {
            decompose: true,
            guided: true,
            collapse: true,
            pair_limit: 16,
            prop_limit: 64,
            lazy: true,
            lazy_batch: 8,
            restart_unit: params.restart_unit,
            reduce_first: params.reduce_first,
            reduce_inc: params.reduce_inc,
            compact_always: params.compact_always,
            learnt_first: true,
        }
    }
}

/// The rules in one flat array: clause `c` has the distinct updates of `N` in
/// `upd[start[c]..mid[c]]` and those of `P` in `upd[mid[c]..start[c + 1]]`. A contradictory
/// clause has an empty range.
struct Rules {
    start: Vec<u32>,
    mid: Vec<u32>,
    upd: Vec<u32>,
}

impl Rules {
    fn build(db: &ClauseDb, n: usize) -> Result<Rules, AbError> {
        let m = db.len();
        let mut start = Vec::with_capacity(m + 1);
        let mut mid = Vec::with_capacity(m);
        let mut upd = Vec::with_capacity(db.num_lits());
        let mut mark = vec![u32::MAX; n];
        let mut seen = vec![u32::MAX; n];
        start.push(0);
        // Validation in the order of `synthesize_levels`, so both report the same clause.
        for c in 0..m {
            let lits = db.clause(c);
            if let Some(l) = lits.iter().find(|l| l.update() as usize >= n) {
                return Err(AbError::UpdateOutOfRange {
                    clause: c,
                    update: l.update(),
                });
            }
            if !(lits.iter().any(|l| l.is_positive()) && lits.iter().any(|l| l.is_negative())) {
                return Err(AbError::Malformed { clause: c });
            }
            if !contradictory(lits, c as u32, &mut mark) {
                // Without contradiction an update occurs with one polarity only, so one mark
                // per update deduplicates both halves.
                for negative in [true, false] {
                    if !negative {
                        mid.push(upd.len() as u32);
                    }
                    for l in lits.iter().filter(|l| l.is_negative() == negative) {
                        let u = l.update();
                        if seen[u as usize] != c as u32 {
                            seen[u as usize] = c as u32;
                            upd.push(u);
                        }
                    }
                }
            } else {
                mid.push(upd.len() as u32);
            }
            start.push(upd.len() as u32);
        }
        Ok(Rules { start, mid, upd })
    }
    #[inline]
    fn neg(&self, c: u32) -> &[u32] {
        &self.upd[self.start[c as usize] as usize..self.mid[c as usize] as usize]
    }
    #[inline]
    fn pos(&self, c: u32) -> &[u32] {
        &self.upd[self.mid[c as usize] as usize..self.start[c as usize + 1] as usize]
    }
    #[inline]
    fn all(&self, c: u32) -> &[u32] {
        &self.upd[self.start[c as usize] as usize..self.start[c as usize + 1] as usize]
    }
    fn is_active(&self, c: u32) -> bool {
        self.start[c as usize] != self.start[c as usize + 1]
    }
}

/// Strongly connected components of a graph in CSR form, by Tarjan's algorithm with an explicit
/// call stack (nesting can be as deep as the graph is large). Component ids are assigned in
/// completion order, so every edge goes from a higher or equal id to a lower or equal one:
/// descending id is a topological order of the condensation. Roots are tried in ascending node
/// id and successors in CSR order, which fixes the result.
pub(crate) fn tarjan(num: usize, offsets: &[u32], targets: &[u32]) -> (Vec<u32>, u32) {
    const UNSEEN: u32 = u32::MAX;
    let mut index = vec![UNSEEN; num];
    let mut low = vec![0u32; num];
    let mut comp = vec![UNSEEN; num];
    let mut stack: Vec<u32> = Vec::new();
    let mut call: Vec<(u32, u32)> = Vec::new();
    let mut next = 0u32;
    let mut count = 0u32;
    for root in 0..num {
        if index[root] != UNSEEN {
            continue;
        }
        index[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root as u32);
        call.push((root as u32, offsets[root]));
        while let Some(top) = call.last_mut() {
            let v = top.0 as usize;
            if top.1 < offsets[v + 1] {
                let w = targets[top.1 as usize] as usize;
                top.1 += 1;
                if index[w] == UNSEEN {
                    index[w] = next;
                    low[w] = next;
                    next += 1;
                    stack.push(w as u32);
                    call.push((w as u32, offsets[w]));
                } else if comp[w] == UNSEEN {
                    // Visited and not yet in a component: still on the stack.
                    low[v] = low[v].min(index[w]);
                }
            } else {
                call.pop();
                if let Some(&(p, _)) = call.last() {
                    low[p as usize] = low[p as usize].min(low[v]);
                }
                if low[v] == index[v] {
                    loop {
                        let w = stack.pop().expect("v is on the stack") as usize;
                        comp[w] = count;
                        if w == v {
                            break;
                        }
                    }
                    count += 1;
                }
            }
        }
    }
    (comp, count)
}

/// Work items of the decomposition, processed from a stack so that the output order is the
/// in-order traversal of the nesting, without recursion.
enum Item {
    /// Updates whose order is settled: append them.
    Emit(Vec<u32>),
    /// A component to decompose again: its updates and its internal clauses (ascending).
    Decompose {
        updates: Vec<u32>,
        clauses: Vec<u32>,
        depth: u32,
    },
    /// An irreducible component for the solver.
    Solve {
        updates: Vec<u32>,
        clauses: Vec<u32>,
    },
}

enum Solved {
    Sat(Vec<u32>),
    /// An irreducible component that has no order: its updates and the rules given to the
    /// solver, which alone admit no order.
    Unsat {
        updates: Vec<u32>,
        clauses: Vec<u32>,
    },
    Budget,
}

/// The outcome of the learn search on one component (local update ids).
enum Learnt {
    /// A valid order.
    Order(Vec<u32>),
    /// No order: original rules (global indices, ascending in the order of the component's
    /// clauses) that alone admit none.
    Proof(Vec<u32>),
    /// `max_dead_ends` ran out: the last candidate order, its stuck prefix first.
    Budget(Vec<u32>),
}

struct Engine<'a> {
    rules: &'a Rules,
    tuning: AbTuning,
    /// Scratch: global update id to local id inside the current subproblem.
    loc: Vec<u32>,
    /// Absolute conflict limit (`u64::MAX`: none).
    limit: u64,
    search: AbSearch,
    /// Dead ends per component in the learn search (`u64::MAX`: none).
    max_dead_ends: u64,
    stats: AbStats,
}

impl<'a> Engine<'a> {
    fn new(
        rules: &'a Rules,
        n: usize,
        tuning: AbTuning,
        limit: u64,
        search: AbSearch,
        max_dead_ends: u64,
    ) -> Self {
        Engine {
            rules,
            tuning,
            loc: vec![u32::MAX; n],
            limit,
            search,
            max_dead_ends,
            stats: AbStats::default(),
        }
    }

    /// Orders `updates` under `clauses` (all of whose updates are in `updates`).
    fn run(&mut self, updates: Vec<u32>, clauses: Vec<u32>) -> Solved {
        let mut order = Vec::with_capacity(updates.len());
        let mut stack = vec![if self.tuning.decompose {
            Item::Decompose {
                updates,
                clauses,
                depth: 1,
            }
        } else {
            Item::Solve { updates, clauses }
        }];
        while let Some(item) = stack.pop() {
            match item {
                Item::Emit(u) => order.extend_from_slice(&u),
                Item::Decompose {
                    updates,
                    clauses,
                    depth,
                } => self.decompose(updates, clauses, depth, &mut stack),
                Item::Solve { updates, clauses } => match self.solve(&updates, &clauses) {
                    Ok(o) => order.extend_from_slice(&o),
                    Err((Outcome::Unknown, _)) => return Solved::Budget,
                    Err((_, given)) => {
                        return Solved::Unsat {
                            updates,
                            clauses: given,
                        }
                    }
                },
            }
        }
        Solved::Sat(order)
    }

    /// One decomposition pass over a subproblem: components of its stringent graph in
    /// topological order, pushed so that they pop in that order.
    ///
    /// A hub alone in its component has all of `N` in earlier and all of `P` in later
    /// components. A hub in a larger component `S` with some `u` of `N` outside `S` has `u`
    /// before all of `S` and some `P` update at or after `S`; symmetrically for `P`. Either way
    /// every order that follows the components satisfies the rule, whatever happens inside `S`.
    /// Only internal clauses (all updates in `S`) remain, and those of different components
    /// share no update.
    ///
    /// Inside a component (from the second pass on) the ends are peeled first, see
    /// `Engine::peel`. The first pass does not peel, so that a rule set whose stringent graph
    /// is acyclic gets an order that respects every stringent rule.
    fn decompose(
        &mut self,
        updates: Vec<u32>,
        clauses: Vec<u32>,
        depth: u32,
        stack: &mut Vec<Item>,
    ) {
        self.stats.rounds = self.stats.rounds.max(depth);
        let given = clauses.len();
        let (head, updates, clauses, tail) = if depth > 1 {
            self.peel(updates, clauses)
        } else {
            (Vec::new(), updates, clauses, Vec::new())
        };
        self.stats.settled_rules += (given - clauses.len()) as u64;
        let rules = self.rules;
        let k = updates.len();
        let total = k + clauses.len();
        for (i, &u) in updates.iter().enumerate() {
            self.loc[u as usize] = i as u32;
        }
        // Stringent graph `N -> hub -> P` in CSR form.
        let mut offsets = vec![0u32; total + 1];
        for (j, &c) in clauses.iter().enumerate() {
            for &u in rules.neg(c) {
                offsets[self.loc[u as usize] as usize + 1] += 1;
            }
            offsets[k + j + 1] += rules.pos(c).len() as u32;
        }
        for i in 0..total {
            offsets[i + 1] += offsets[i];
        }
        let mut fill = offsets[..total].to_vec();
        let mut targets = vec![0u32; offsets[total] as usize];
        for (j, &c) in clauses.iter().enumerate() {
            let hub = (k + j) as u32;
            for &u in rules.neg(c) {
                let from = self.loc[u as usize] as usize;
                targets[fill[from] as usize] = hub;
                fill[from] += 1;
            }
            for &w in rules.pos(c) {
                targets[fill[k + j] as usize] = self.loc[w as usize];
                fill[k + j] += 1;
            }
        }
        drop(fill);
        let (comp, count) = tarjan(total, &offsets, &targets);
        drop(targets);
        drop(offsets);

        // Members of each component, ascending local id (updates first, then hubs).
        let count = count as usize;
        let mut cstart = vec![0u32; count + 1];
        for &c in &comp {
            cstart[c as usize + 1] += 1;
        }
        for i in 0..count {
            cstart[i + 1] += cstart[i];
        }
        let mut cfill = cstart[..count].to_vec();
        let mut members = vec![0u32; total];
        for (v, &c) in comp.iter().enumerate() {
            members[cfill[c as usize] as usize] = v as u32;
            cfill[c as usize] += 1;
        }
        drop(cfill);

        let mut items = Vec::new();
        let mut emit: Vec<u32> = head;
        for c in (0..count).rev() {
            let ms = &members[cstart[c] as usize..cstart[c + 1] as usize];
            let split = ms.partition_point(|&v| (v as usize) < k);
            let ups: Vec<u32> = ms[..split].iter().map(|&v| updates[v as usize]).collect();
            let mut internal = Vec::new();
            for &h in &ms[split..] {
                let cl = clauses[h as usize - k];
                if rules
                    .all(cl)
                    .iter()
                    .all(|&u| comp[self.loc[u as usize] as usize] as usize == c)
                {
                    internal.push(cl);
                }
            }
            // The other hubs of this component belong to rules that span components.
            self.stats.settled_rules += (ms.len() - split - internal.len()) as u64;
            if internal.is_empty() {
                emit.extend_from_slice(&ups);
                continue;
            }
            if !emit.is_empty() {
                items.push(Item::Emit(std::mem::take(&mut emit)));
            }
            if internal.len() == ms.len() - split {
                // Every hub is internal: the subproblem's graph is this strongly connected
                // component itself, so another pass would not split it.
                items.push(Item::Solve {
                    updates: ups,
                    clauses: internal,
                });
            } else {
                items.push(Item::Decompose {
                    updates: ups,
                    clauses: internal,
                    depth: depth + 1,
                });
            }
        }
        emit.extend_from_slice(&tail);
        if !emit.is_empty() {
            items.push(Item::Emit(emit));
        }
        stack.extend(items.into_iter().rev());
    }

    /// Peels the ends of a subproblem in linear time: an update in no `P` of an unsatisfied
    /// clause can be applied first, and one in no `N` of an unsatisfied clause can be applied
    /// last. Neither move loses an order (applying such an update first cannot make a clause
    /// true and only satisfies clauses; the second is the same argument on the reversed order
    /// with `N` and `P` swapped), and each satisfies the clauses it is in, which can free more
    /// updates. Plain re-decomposition reaches the same components, but only one step of such a
    /// cascade per pass, which is quadratic on long chains.
    ///
    /// Returns the updates to apply first (in order), the remaining updates and the remaining
    /// unsatisfied clauses (all their updates remain), and the updates to apply last (in order).
    fn peel(
        &mut self,
        updates: Vec<u32>,
        clauses: Vec<u32>,
    ) -> (Vec<u32>, Vec<u32>, Vec<u32>, Vec<u32>) {
        let rules = self.rules;
        let k = updates.len();
        let mc = clauses.len();
        for (i, &u) in updates.iter().enumerate() {
            self.loc[u as usize] = i as u32;
        }
        // Per update: unsatisfied clauses that hold it in `P` (`indeg`) and in `N` (`outdeg`),
        // and its occurrences as `clause << 1 | in_p`.
        let mut indeg = vec![0u32; k];
        let mut outdeg = vec![0u32; k];
        let mut ostart = vec![0u32; k + 1];
        for &c in &clauses {
            for &u in rules.neg(c) {
                outdeg[self.loc[u as usize] as usize] += 1;
            }
            for &w in rules.pos(c) {
                indeg[self.loc[w as usize] as usize] += 1;
            }
        }
        for i in 0..k {
            ostart[i + 1] = ostart[i] + indeg[i] + outdeg[i];
        }
        let mut fill = ostart[..k].to_vec();
        let mut occ = vec![0u32; ostart[k] as usize];
        for (j, &c) in clauses.iter().enumerate() {
            for (side, part) in [(0, rules.neg(c)), (1, rules.pos(c))] {
                for &u in part {
                    let i = self.loc[u as usize] as usize;
                    occ[fill[i] as usize] = (j as u32) << 1 | side;
                    fill[i] += 1;
                }
            }
        }
        drop(fill);
        let mut queue: Vec<u32> = (0..k as u32)
            .filter(|&i| indeg[i as usize] == 0 || outdeg[i as usize] == 0)
            .collect();
        if queue.is_empty() {
            return (Vec::new(), updates, clauses, Vec::new());
        }
        let mut removed = vec![false; k];
        let mut sat = vec![false; mc];
        let (mut head, mut tail) = (Vec::new(), Vec::new());
        let mut q = 0;
        while q < queue.len() {
            let i = queue[q] as usize;
            q += 1;
            if removed[i] {
                continue;
            }
            removed[i] = true;
            // First if nothing unsatisfied needs it applied late; else last.
            let side = if indeg[i] == 0 {
                head.push(updates[i]);
                0
            } else {
                tail.push(updates[i]);
                1
            };
            for &o in &occ[ostart[i] as usize..ostart[i + 1] as usize] {
                let j = (o >> 1) as usize;
                if o & 1 != side || sat[j] {
                    continue;
                }
                sat[j] = true;
                for &u in rules.neg(clauses[j]) {
                    let v = self.loc[u as usize] as usize;
                    outdeg[v] -= 1;
                    if outdeg[v] == 0 && !removed[v] {
                        queue.push(v as u32);
                    }
                }
                for &w in rules.pos(clauses[j]) {
                    let v = self.loc[w as usize] as usize;
                    indeg[v] -= 1;
                    if indeg[v] == 0 && !removed[v] {
                        queue.push(v as u32);
                    }
                }
            }
        }
        tail.reverse();
        let rest_u: Vec<u32> = (0..k)
            .filter(|&i| !removed[i])
            .map(|i| updates[i])
            .collect();
        let rest_c: Vec<u32> = (0..mc).filter(|&j| !sat[j]).map(|j| clauses[j]).collect();
        (head, rest_u, rest_c, tail)
    }

    /// The exact search on one irreducible component: its updates in a valid order, or why
    /// there is none (`Unsat`, or `Unknown` when the budget ran out) together with the rules
    /// that the solver was given (ascending in the order of `clauses`). On `Unsat` those rules
    /// alone admit no order.
    ///
    /// With lazy rules the solver starts from no rule at all: a candidate order (the greedy
    /// one) is checked against every rule, and only violated rules are added, `lazy_batch` at a
    /// time and smallest first, until the candidate satisfies all of them or the added rules
    /// have no order. Each round adds at least one rule, so the loop ends; both exits are
    /// exact, since an answer is checked against every rule and an unsatisfiable set of added
    /// rules is a subset of the component's.
    fn solve(&mut self, updates: &[u32], clauses: &[u32]) -> Result<Vec<u32>, (Outcome, Vec<u32>)> {
        let rules = self.rules;
        let k = updates.len();
        let mc = clauses.len();
        self.stats.components += 1;
        self.stats.component_updates += k as u64;
        self.stats.component_clauses += mc as u64;
        if mc as u64 > self.stats.largest_clauses || self.stats.components == 1 {
            self.stats.largest_clauses = mc as u64;
            self.stats.largest_updates = k as u64;
        }
        for (i, &u) in updates.iter().enumerate() {
            self.loc[u as usize] = i as u32;
        }
        // Each clause's local updates, `N` then `P`.
        let mut cstart = Vec::with_capacity(mc + 1);
        let mut nsplit = Vec::with_capacity(mc);
        let mut local: Vec<u32> = Vec::new();
        for &c in clauses {
            cstart.push(local.len() as u32);
            local.extend(rules.neg(c).iter().map(|&u| self.loc[u as usize]));
            nsplit.push(local.len() as u32);
            local.extend(rules.pos(c).iter().map(|&u| self.loc[u as usize]));
        }
        cstart.push(local.len() as u32);
        let cl = Local {
            cstart: &cstart,
            nsplit: &nsplit,
            local: &local,
        };
        let global = |order: Vec<u32>| order.iter().map(|&u| updates[u as usize]).collect();
        // The first irreducible component starts the first candidate order of all updates;
        // the other components' first orders belong to the same candidate.
        if self.stats.components == 1 {
            self.stats.candidates += 1;
        }

        // The greedy guess. A valid one is the answer: the solver would only confirm it. The
        // learn search starts from the same greedy order and goes on from its dead ends.
        let guess = if self.search == AbSearch::Learn {
            match self.learn(k, &cl, clauses) {
                Learnt::Order(order) => return Ok(global(order)),
                Learnt::Proof(given) => return Err((Outcome::Unsat, given)),
                Learnt::Budget(last) => {
                    self.stats.handoffs += 1;
                    Some(last)
                }
            }
        } else if self.tuning.guided {
            let (guess, valid) = greedy(k, &cstart, &nsplit, &local);
            if valid {
                self.stats.initial_order_valid += 1;
                return Ok(global(guess));
            }
            Some(guess)
        } else {
            None
        };
        self.stats.solver_components += 1;
        if !self.tuning.lazy {
            let all: Vec<u32> = (0..mc as u32).collect();
            self.count_handed(k, &cl, &all);
            return match self.round(k, &cl, &all, guess.as_deref()) {
                Ok(order) => {
                    self.stats.candidates += 1;
                    Ok(global(order))
                }
                Err(o) => Err((o, clauses.to_vec())),
            };
        }

        let mut cand: Vec<u32> = guess.unwrap_or_else(|| (0..k as u32).collect());
        let mut pos = vec![0u32; k];
        let mut selected = vec![false; mc];
        let mut chosen: Vec<u32> = Vec::new();
        let batch = self.tuning.lazy_batch.max(1) as usize;
        loop {
            for (i, &u) in cand.iter().enumerate() {
                pos[u as usize] = i as u32;
            }
            // Violated rules not yet given to the solver, smallest first (`|N| * |P|`, then
            // index): small rules make short cycles and so short conflict clauses.
            let mut violated: Vec<(u64, u32)> = (0..mc)
                .filter(|&j| !selected[j] && !cl.satisfied(j, &pos))
                .map(|j| (cl.pairs(j), j as u32))
                .collect();
            if violated.is_empty() {
                self.count_handed(k, &cl, &chosen);
                return Ok(global(cand));
            }
            violated.sort_unstable();
            for &(_, j) in violated.iter().take(batch) {
                selected[j as usize] = true;
            }
            chosen = (0..mc as u32).filter(|&j| selected[j as usize]).collect();
            match self.round(k, &cl, &chosen, Some(&cand)) {
                Ok(order) => {
                    self.stats.candidates += 1;
                    cand = order;
                }
                Err(o) => {
                    self.count_handed(k, &cl, &chosen);
                    return Err((o, chosen.iter().map(|&j| clauses[j as usize]).collect()));
                }
            }
        }
    }

    /// The learn search on one irreducible component (design.md, section 5, "The learn
    /// search").
    ///
    /// The greedy order of [`greedy_pass`] is Kahn's loop on the A-B rules. When it is stuck,
    /// every update `u` left is blocked by a rule `c_u` (`u` is its last unapplied `P` update
    /// and none of its `N` is applied), so `u` waits for one of `N(c_u)`, all unapplied. In
    /// this waiting graph every node has an edge and none points to itself (`N` is not empty,
    /// and `N` and `P` are disjoint), so it has a sink component of two or more updates: a
    /// knot `K`, whose updates wait only for each other. With `B` the other `P` updates of their
    /// blockers (all applied), every safe order satisfies the A-B rule "one of `K` before the
    /// last of `B`": the first update `u` of `K` in it has all of `N(c_u)` after it, so the last
    /// update of `P(c_u)` is after it too and lies in `B`. The dead end is a bad state of the
    /// learnt rule, so the loop, restarted with it, never reaches that state again; there are
    /// finitely many states. A knot with an empty `B` waits for nothing applied: its first
    /// update in any order breaks its rule, so there is no order, and the rules behind it
    /// (premises of learnt rules unwound) are the proof. With `learnt_first` the next passes rank
    /// the updates first by the unsatisfied learnt rules they satisfy, so that a knot's updates
    /// come early; among thousands of original rules, one more would hardly change the ranking.
    fn learn(&mut self, k: usize, cl: &Local, clauses: &[u32]) -> Learnt {
        let mc = cl.nsplit.len();
        // The component's rules, then the learnt ones. Learnt rule `mc + i` follows from the
        // rules `premises[pstart[i]..pstart[i + 1]]`, all of a lower index.
        let mut cstart = cl.cstart.to_vec();
        let mut nsplit = cl.nsplit.to_vec();
        let mut local = cl.local.to_vec();
        let mut pstart: Vec<u32> = vec![0];
        let mut premises: Vec<u32> = Vec::new();
        let mut mark = vec![u32::MAX; k];
        let mut index = vec![u32::MAX; k];
        let mut dead_ends = 0u64;
        let learnt_from = if self.tuning.learnt_first {
            mc
        } else {
            usize::MAX
        };
        loop {
            let stuck = match greedy_pass(k, &cstart, &nsplit, &local, learnt_from) {
                Pass::Order(order) => {
                    if dead_ends == 0 {
                        self.stats.initial_order_valid += 1;
                    } else {
                        self.stats.learn_components += 1;
                    }
                    return Learnt::Order(order);
                }
                Pass::Stuck(s) => s,
            };
            dead_ends += 1;
            self.stats.dead_ends += 1;

            // The waiting graph on the updates left, in CSR form over their positions in
            // `stuck.rest`.
            let rest = &stuck.rest;
            let r = rest.len();
            for (i, &u) in rest.iter().enumerate() {
                index[u as usize] = i as u32;
            }
            let neg = |j: u32| &local[cstart[j as usize] as usize..nsplit[j as usize] as usize];
            let pos = |j: u32| &local[nsplit[j as usize] as usize..cstart[j as usize + 1] as usize];
            let mut offsets = vec![0u32; r + 1];
            let mut targets: Vec<u32> = Vec::new();
            for (i, &j) in stuck.blocker.iter().enumerate() {
                for &a in neg(j) {
                    debug_assert!(index[a as usize] != u32::MAX, "a blocker has N applied");
                    targets.push(index[a as usize]);
                }
                offsets[i + 1] = targets.len() as u32;
            }
            let (comp, count) = tarjan(r, &offsets, &targets);
            let mut sink = vec![true; count as usize];
            for i in 0..r {
                for &t in &targets[offsets[i] as usize..offsets[i + 1] as usize] {
                    if comp[i] != comp[t as usize] {
                        sink[comp[i] as usize] = false;
                    }
                }
            }
            // One rule per knot, in ascending component id: (`N`, `P`, premises), the updates
            // ascending.
            let mut knots: Vec<(Vec<u32>, Vec<u32>, Vec<u32>)> = Vec::new();
            for c in (0..count).filter(|&c| sink[c as usize]) {
                let members: Vec<usize> = (0..r).filter(|&i| comp[i] == c).collect();
                debug_assert!(members.len() >= 2, "a knot has two or more updates");
                let mut b = Vec::new();
                for &i in &members {
                    for &w in pos(stuck.blocker[i]) {
                        if w != rest[i] && mark[w as usize] != c {
                            debug_assert!(index[w as usize] == u32::MAX, "B is applied");
                            mark[w as usize] = c;
                            b.push(w);
                        }
                    }
                }
                b.sort_unstable();
                let a: Vec<u32> = members.iter().map(|&i| rest[i]).collect();
                let why: Vec<u32> = members.iter().map(|&i| stuck.blocker[i]).collect();
                knots.push((a, b, why));
            }
            for &u in rest {
                index[u as usize] = u32::MAX;
            }
            for (_, b, _) in &knots {
                for &w in b {
                    mark[w as usize] = u32::MAX;
                }
            }

            if let Some((_, _, why)) = knots.iter().find(|(_, b, _)| b.is_empty()) {
                // The proof: the knot's blockers, learnt rules replaced by their premises.
                let total = cstart.len() - 1;
                let mut seen = vec![false; total];
                let mut stack: Vec<u32> = why.clone();
                let mut proof: Vec<u32> = Vec::new();
                while let Some(j) = stack.pop() {
                    if std::mem::replace(&mut seen[j as usize], true) {
                        continue;
                    }
                    let j = j as usize;
                    if j < mc {
                        proof.push(j as u32);
                    } else {
                        let i = j - mc;
                        stack.extend_from_slice(
                            &premises[pstart[i] as usize..pstart[i + 1] as usize],
                        );
                    }
                }
                proof.sort_unstable();
                self.stats.proof_rules += proof.len() as u64;
                return Learnt::Proof(proof.iter().map(|&j| clauses[j as usize]).collect());
            }
            if dead_ends >= self.max_dead_ends {
                let mut last = stuck.prefix;
                last.extend_from_slice(&stuck.rest);
                return Learnt::Budget(last);
            }
            for (a, b, why) in knots {
                self.stats.learnt_rules += 1;
                self.stats.learnt_a_updates += a.len() as u64;
                self.stats.learnt_b_updates += b.len() as u64;
                local.extend_from_slice(&a);
                nsplit.push(local.len() as u32);
                local.extend_from_slice(&b);
                cstart.push(local.len() as u32);
                premises.extend_from_slice(&why);
                pstart.push(premises.len() as u32);
            }
            // The next candidate order: the loop again, under the learnt rules.
            self.stats.candidates += 1;
        }
    }

    /// Adds the rules handed to the solver for one component, and their distinct updates.
    fn count_handed(&mut self, k: usize, cl: &Local, chosen: &[u32]) {
        let mut seen = vec![false; k];
        for &j in chosen {
            for &u in cl.all(j as usize) {
                seen[u as usize] = true;
            }
        }
        self.stats.solver_rules += chosen.len() as u64;
        self.stats.solver_updates += seen.iter().filter(|&&b| b).count() as u64;
    }

    /// One solver run on the rules `chosen` (local clause indices) of a component with `k`
    /// updates, all of which are theory nodes, guided by the candidate order `cand` if given.
    /// Returns the theory's final order of the updates (local ids).
    fn round(
        &mut self,
        k: usize,
        cl: &Local,
        chosen: &[u32],
        cand: Option<&[u32]>,
    ) -> Result<Vec<u32>, Outcome> {
        self.stats.solver_rounds += 1;
        let mut pos = vec![0u32; if cand.is_some() { k } else { 0 }];
        if let Some(g) = cand {
            for (i, &u) in g.iter().enumerate() {
                pos[u as usize] = i as u32;
            }
        }

        // Hub encoding: one edge variable per literal occurrence, a hub node per clause, and two
        // Boolean clauses (some in-edge `u -> hub`, some out-edge `hub -> w`). A clause with a
        // single `N` or a single `P` update, or with few pairs (`|N| * |P|` at most
        // `pair_limit`), is encoded by its pairs instead, as in the paper's formula: one Boolean
        // clause over the edges `u -> w`. Pair edges are shared by every clause that has the
        // pair, so what is learnt about a pair holds for all of them, and the cycles are shorter.
        // With a candidate, the edges from the earliest `N` update and to the latest `P` update
        // start true and every other edge starts false.
        let mut edges: Vec<(u32, u32)> = Vec::new();
        let mut pair_var: HashMap<(u32, u32), u32> = HashMap::new();
        let mut cl_lits: Vec<u32> = Vec::new();
        let mut cl_start: Vec<u32> = vec![0];
        let mut phase_true: Vec<u32> = Vec::new();
        let mut hub_after: Vec<(u32, u32)> = Vec::new();
        let mut num_nodes = k as u32;
        let pair_limit = self.tuning.pair_limit as usize;
        for &j in chosen {
            let ns = cl.neg(j as usize);
            let ps = cl.pos(j as usize);
            let (first, last) = if cand.is_some() {
                (
                    *ns.iter().min_by_key(|&&u| pos[u as usize]).expect("N"),
                    *ps.iter().max_by_key(|&&w| pos[w as usize]).expect("P"),
                )
            } else {
                (u32::MAX, u32::MAX)
            };
            let pairs = (self.tuning.collapse && (ns.len() == 1 || ps.len() == 1))
                || ns.len() * ps.len() <= pair_limit;
            if pairs {
                for &u in ns {
                    for &w in ps {
                        let v = *pair_var.entry((u, w)).or_insert_with(|| {
                            edges.push((u, w));
                            edges.len() as u32 - 1
                        });
                        cl_lits.push(v << 1);
                        if u == first && w == last {
                            phase_true.push(v);
                        }
                    }
                }
                cl_start.push(cl_lits.len() as u32);
            } else {
                let hub = num_nodes;
                num_nodes += 1;
                for (side, part) in [(0, ns), (1, ps)] {
                    for &u in part {
                        let v = edges.len() as u32;
                        edges.push(if side == 0 { (u, hub) } else { (hub, u) });
                        cl_lits.push(v << 1);
                        if u == if side == 0 { first } else { last } {
                            phase_true.push(v);
                        }
                    }
                    cl_start.push(cl_lits.len() as u32);
                }
                if cand.is_some() {
                    hub_after.push((pos[first as usize], hub));
                }
            }
        }
        drop(pair_var);
        let nvars = edges.len();
        // Initial topological order: the candidate with each hub right after the earliest
        // update of its `N`, so that every edge that starts true points forward when the
        // candidate satisfies its rule. Without a candidate: updates in index order, then the
        // hubs.
        let initial: Vec<u32> = match cand {
            Some(g) => {
                hub_after.sort_unstable();
                let mut init = Vec::with_capacity(num_nodes as usize);
                let mut a = 0;
                for (i, &u) in g.iter().enumerate() {
                    init.push(u);
                    while a < hub_after.len() && hub_after[a].0 == i as u32 {
                        init.push(hub_after[a].1);
                        a += 1;
                    }
                }
                init
            }
            None => (0..num_nodes).collect(),
        };
        drop((pos, hub_after));

        let theory = Acyclic::new(
            num_nodes as usize,
            &edges,
            &initial,
            self.tuning.prop_limit as usize,
        );
        drop(edges);
        drop(initial);
        let params = sat::Params {
            restart_unit: self.tuning.restart_unit,
            reduce_first: self.tuning.reduce_first,
            reduce_inc: self.tuning.reduce_inc,
            compact_always: self.tuning.compact_always,
        };
        let mut solver = Solver::new(nvars, theory, params);
        // Deciding the likely edges first satisfies every Boolean clause after about one
        // decision per clause when the candidate is valid; the rest stay unassigned (false).
        for &v in &phase_true {
            solver.set_phase(v, true);
            solver.prefer(v);
        }
        for w in cl_start.windows(2) {
            solver.add_clause(&cl_lits[w[0] as usize..w[1] as usize]);
        }
        drop((cl_lits, cl_start, phase_true));
        let remaining = self.limit.saturating_sub(self.stats.conflicts);
        let outcome = solver.solve(remaining);
        self.stats.add(&solver.counters);
        if outcome != Outcome::Sat {
            return Err(outcome);
        }
        // The theory's order is topological for every chosen edge, so restricted to the
        // updates it satisfies every chosen rule.
        Ok(solver
            .theory
            .order()
            .iter()
            .copied()
            .filter(|&v| (v as usize) < k)
            .collect())
    }
}

/// The clauses of one component in local update ids: clause `j` has its `N` in
/// `local[cstart[j]..nsplit[j]]` and its `P` in `local[nsplit[j]..cstart[j + 1]]`.
struct Local<'a> {
    cstart: &'a [u32],
    nsplit: &'a [u32],
    local: &'a [u32],
}

impl Local<'_> {
    fn neg(&self, j: usize) -> &[u32] {
        &self.local[self.cstart[j] as usize..self.nsplit[j] as usize]
    }
    fn pos(&self, j: usize) -> &[u32] {
        &self.local[self.nsplit[j] as usize..self.cstart[j + 1] as usize]
    }
    fn all(&self, j: usize) -> &[u32] {
        &self.local[self.cstart[j] as usize..self.cstart[j + 1] as usize]
    }
    fn pairs(&self, j: usize) -> u64 {
        self.neg(j).len() as u64 * self.pos(j).len() as u64
    }
    /// The A-B rule of clause `j` under the positions `pos`: `min pos(N) < max pos(P)`.
    fn satisfied(&self, j: usize, pos: &[u32]) -> bool {
        let first = self.neg(j).iter().map(|&u| pos[u as usize]).min();
        let last = self.pos(j).iter().map(|&w| pos[w as usize]).max();
        first < last
    }
}

/// The greedy guess of an order for one component, by the safe-prefix rule (see
/// [`greedy_pass`]). Returns the order and whether it is valid (the greedy never got stuck);
/// when stuck, the updates left follow the stuck prefix in ascending id.
fn greedy(k: usize, var_start: &[u32], nsplit: &[u32], local: &[u32]) -> (Vec<u32>, bool) {
    match greedy_pass(k, var_start, nsplit, local, usize::MAX) {
        Pass::Order(order) => (order, true),
        Pass::Stuck(s) => {
            let mut order = s.prefix;
            order.extend_from_slice(&s.rest);
            (order, false)
        }
    }
}

/// Where [`greedy_pass`] got stuck.
struct Stuck {
    /// The updates applied, in order.
    prefix: Vec<u32>,
    /// The updates left, ascending; each is blocked.
    rest: Vec<u32>,
    /// For each of `rest`, a clause that blocks it: it is the clause's last unapplied `P`
    /// update and no `N` update is applied. The one with the fewest `P` updates, then the fewest
    /// `N` updates, then the lowest index (small `P` sides make small learnt rules).
    blocker: Vec<u32>,
}

/// The outcome of [`greedy_pass`].
enum Pass {
    /// A valid order.
    Order(Vec<u32>),
    /// Every update left is blocked.
    Stuck(Stuck),
}

/// The greedy order of one component by the safe-prefix rule: Kahn's loop on the A-B rules.
/// Clause `j` has its `N` in `local[var_start[j]..nsplit[j]]` and its `P` in
/// `local[nsplit[j]..var_start[j + 1]]` (local update ids below `k`). With `A` the applied set,
/// applying `u` is unsafe iff some clause has `u` as its last unapplied `P` update and no `N`
/// update applied; any other update may come next, and the ranking below picks one. Clauses
/// from `learnt_from` on are learnt rules, which the ranking puts first (`usize::MAX`: none).
fn greedy_pass(
    k: usize,
    var_start: &[u32],
    nsplit: &[u32],
    local: &[u32],
    learnt_from: usize,
) -> Pass {
    let mc = nsplit.len();
    // Occurrences of each update in `N` and in `P` (CSR).
    let mut nstart = vec![0u32; k + 1];
    let mut pstart = vec![0u32; k + 1];
    for j in 0..mc {
        for &u in &local[var_start[j] as usize..nsplit[j] as usize] {
            nstart[u as usize + 1] += 1;
        }
        for &u in &local[nsplit[j] as usize..var_start[j + 1] as usize] {
            pstart[u as usize + 1] += 1;
        }
    }
    for i in 0..k {
        nstart[i + 1] += nstart[i];
        pstart[i + 1] += pstart[i];
    }
    let mut nocc = vec![0u32; nstart[k] as usize];
    let mut pocc = vec![0u32; pstart[k] as usize];
    let (mut nf, mut pf) = (nstart[..k].to_vec(), pstart[..k].to_vec());
    for j in 0..mc {
        for &u in &local[var_start[j] as usize..nsplit[j] as usize] {
            nocc[nf[u as usize] as usize] = j as u32;
            nf[u as usize] += 1;
        }
        for &u in &local[nsplit[j] as usize..var_start[j + 1] as usize] {
            pocc[pf[u as usize] as usize] = j as u32;
            pf[u as usize] += 1;
        }
    }
    drop((nf, pf));
    let neg = |j: usize| &local[var_start[j] as usize..nsplit[j] as usize];
    let pos = |j: usize| &local[nsplit[j] as usize..var_start[j + 1] as usize];

    let mut applied = vec![false; k];
    let mut sat = vec![false; mc];
    let mut punapplied: Vec<u32> = (0..mc).map(|j| pos(j).len() as u32).collect();
    // Unsatisfied clauses that hold `u` in `N` (applying `u` satisfies them) and in `P`, and
    // unsatisfied learnt rules that hold `u` in `N`.
    let mut unsat_n: Vec<u32> = (0..k).map(|u| nstart[u + 1] - nstart[u]).collect();
    let mut unsat_ln = vec![0u32; k];
    for j in learnt_from.min(mc)..mc {
        for &u in neg(j) {
            unsat_ln[u as usize] += 1;
        }
    }
    let mut unsat_p: Vec<u32> = (0..k).map(|u| pstart[u + 1] - pstart[u]).collect();
    // Unsatisfied clauses in which `u` is the last unapplied `P` update.
    let mut blocking = vec![0u32; k];
    for j in 0..mc {
        if let [w] = pos(j) {
            blocking[*w as usize] += 1;
        }
    }
    // Updates that are in no unsatisfied `P` are always safe and never hurt: they go first,
    // smallest id first. The others are ranked by the learnt rules they satisfy (a learnt rule
    // asks for one of its knot early, and among many original rules one more would hardly move
    // the ranking), then by the clauses they satisfy, then by the unsatisfied clauses they are
    // in `P` of, then by id. Entries are lazy: re-pushed on change, checked on pop.
    let mut free: BinaryHeap<Reverse<u32>> = BinaryHeap::new();
    let mut cand: BinaryHeap<(u32, u32, Reverse<u32>, Reverse<u32>)> = BinaryHeap::new();
    for u in 0..k {
        if unsat_p[u] == 0 {
            free.push(Reverse(u as u32));
        } else if blocking[u] == 0 {
            cand.push((
                unsat_ln[u],
                unsat_n[u],
                Reverse(unsat_p[u]),
                Reverse(u as u32),
            ));
        }
    }
    let mut order = Vec::with_capacity(k);
    while order.len() < k {
        let mut pick = None;
        while let Some(Reverse(u)) = free.pop() {
            if !applied[u as usize] {
                pick = Some(u);
                break;
            }
        }
        if pick.is_none() {
            while let Some((l, g, Reverse(p), Reverse(u))) = cand.pop() {
                let ui = u as usize;
                if !applied[ui]
                    && blocking[ui] == 0
                    && unsat_p[ui] > 0
                    && l == unsat_ln[ui]
                    && g == unsat_n[ui]
                    && p == unsat_p[ui]
                {
                    pick = Some(u);
                    break;
                }
            }
        }
        let Some(u) = pick else {
            break;
        };
        let ui = u as usize;
        applied[ui] = true;
        order.push(u);
        for &j in &pocc[pstart[ui] as usize..pstart[ui + 1] as usize] {
            let j = j as usize;
            punapplied[j] -= 1;
            if !sat[j] {
                debug_assert!(punapplied[j] > 0, "the greedy applied an unsafe update");
                if punapplied[j] == 1 {
                    let w = pos(j)
                        .iter()
                        .find(|&&w| !applied[w as usize])
                        .expect("one left");
                    blocking[*w as usize] += 1;
                }
            }
        }
        for &j in &nocc[nstart[ui] as usize..nstart[ui + 1] as usize] {
            let j = j as usize;
            if sat[j] {
                continue;
            }
            sat[j] = true;
            let learnt = u32::from(j >= learnt_from);
            for &w in neg(j) {
                unsat_n[w as usize] -= 1;
                unsat_ln[w as usize] -= learnt;
            }
            for &w in pos(j) {
                let wi = w as usize;
                unsat_p[wi] -= 1;
                if !applied[wi] && punapplied[j] == 1 {
                    blocking[wi] -= 1;
                }
            }
            for &w in neg(j).iter().chain(pos(j)) {
                let wi = w as usize;
                if applied[wi] {
                    continue;
                }
                if unsat_p[wi] == 0 {
                    free.push(Reverse(w));
                } else if blocking[wi] == 0 {
                    cand.push((unsat_ln[wi], unsat_n[wi], Reverse(unsat_p[wi]), Reverse(w)));
                }
            }
        }
    }
    if order.len() == k {
        return Pass::Order(order);
    }
    let rest: Vec<u32> = (0..k as u32).filter(|&u| !applied[u as usize]).collect();
    let blocker = rest
        .iter()
        .map(|&u| {
            let ui = u as usize;
            pocc[pstart[ui] as usize..pstart[ui + 1] as usize]
                .iter()
                .copied()
                .filter(|&j| !sat[j as usize] && punapplied[j as usize] == 1)
                .min_by_key(|&j| (pos(j as usize).len(), neg(j as usize).len(), j))
                .expect("an update left at a dead end is blocked")
        })
        .collect();
    Pass::Stuck(Stuck {
        prefix: order,
        rest,
        blocker,
    })
}

/// Exact synthesis on the A-B rules: an order of `0..num_updates` that satisfies the A-B rule
/// of every clause, or a proof that none exists.
///
/// Input handling is that of [`crate::synthesize_levels`]: a clause with both polarities of one
/// update is ignored, one without a negative or without a positive literal is
/// [`AbError::Malformed`], and `db` need not be normalized. Any input works, cyclic or not; on a
/// rule set whose stringent graph is acyclic the result has the levels of
/// [`crate::synthesize_levels`].
///
/// The stringent graph is decomposed into strongly connected components first (repeatedly,
/// until each remaining component is irreducible); a greedy order settles a component when it
/// can, and otherwise the solver gets the rules that its candidate order violates, a few at a
/// time, until a candidate satisfies every rule or the rules given admit no order. With
/// [`AbSearch::Learn`] the greedy order goes on from its dead ends instead, learning an A-B rule
/// at each, and the solver takes over only when `max_dead_ends` runs out. On an unsatisfiable
/// rule set the error names a subset of the rules given to the solver (or behind the learn
/// search's proof) for the first unsatisfiable component that is unsatisfiable on its own,
/// shrunk by chunked deletion within a bounded number of further conflicts.
pub fn synthesize_ab(
    db: &ClauseDb,
    num_updates: usize,
    opts: &AbOptions,
) -> Result<AbOrder, AbError> {
    synthesize_ab_tuned(db, num_updates, opts, &AbTuning::default())
}

/// [`synthesize_ab`] with internal settings, for tests and measurements.
#[doc(hidden)]
pub fn synthesize_ab_tuned(
    db: &ClauseDb,
    num_updates: usize,
    opts: &AbOptions,
    tuning: &AbTuning,
) -> Result<AbOrder, AbError> {
    let n = num_updates;
    assert!(
        n + db.len() < u32::MAX as usize,
        "too many updates and clauses for u32 node ids"
    );
    let rules = Rules::build(db, n)?;
    let active: Vec<u32> = (0..db.len() as u32)
        .filter(|&c| rules.is_active(c))
        .collect();
    let limit = match opts.max_conflicts {
        0 => u64::MAX,
        m => m,
    };
    let max_dead_ends = match opts.max_dead_ends {
        0 => u64::MAX,
        m => m,
    };
    let search = (opts.search, max_dead_ends);
    let mut engine = Engine::new(&rules, n, *tuning, limit, search.0, search.1);
    let mut in_rule = vec![false; n];
    for &c in &active {
        for &u in rules.all(c) {
            in_rule[u as usize] = true;
        }
    }
    engine.stats.rules = active.len() as u64;
    engine.stats.rule_updates = in_rule.iter().filter(|&&b| b).count() as u64;
    drop(in_rule);
    match engine.run((0..n as u32).collect(), active) {
        Solved::Sat(order) => {
            let levels = levels_from_order(db, &order, n)
                .unwrap_or_else(|e| panic!("the exact search produced an invalid order: {e}"));
            Ok(AbOrder {
                levels,
                stats: engine.stats,
            })
        }
        Solved::Budget => Err(AbError::Budget {
            stats: Box::new(engine.stats),
        }),
        Solved::Unsat { updates, clauses } => {
            let used = engine.stats.conflicts;
            let mut budget = used.saturating_mul(10).saturating_add(100_000);
            if limit != u64::MAX {
                budget = budget.min(limit - used.min(limit));
            }
            // Work bound: 64 times the component's size plus 10^8 (a few seconds at most).
            let size = updates.len() as u64
                + clauses
                    .iter()
                    .map(|&c| rules.all(c).len() as u64)
                    .sum::<u64>();
            let work = size.saturating_mul(64).saturating_add(100_000_000);
            let (clauses, minimal) =
                shrink(&rules, n, *tuning, search, updates, clauses, budget, work);
            Err(AbError::Unsatisfiable {
                clauses: clauses.into_iter().map(|c| c as usize).collect(),
                minimal,
                stats: Box::new(engine.stats),
            })
        }
    }
}

/// Shrinks an unsatisfiable clause set by chunked deletion: drop a chunk, solve the rest with
/// decomposition and solver, keep the deletion if still unsatisfiable (then continue from the
/// unsatisfiable component the solve reported, which can be smaller still), and halve the chunk
/// size down to one. A completed pass with chunk size one leaves a minimal set: every element
/// was needed for a superset of the final set, and subsets of satisfiable sets are
/// satisfiable. Conflicts are bounded by `budget`, and the size of the inputs solved (updates
/// plus literals, summed over the attempts) by `work`, since satisfiable attempts can cost much
/// time without a conflict; when either runs out the current set is returned with `false`.
#[allow(clippy::too_many_arguments)]
fn shrink(
    rules: &Rules,
    n: usize,
    tuning: AbTuning,
    (search, max_dead_ends): (AbSearch, u64),
    mut updates: Vec<u32>,
    mut cur: Vec<u32>,
    budget: u64,
    work: u64,
) -> (Vec<u32>, bool) {
    let mut engine = Engine::new(rules, n, tuning, budget, search, max_dead_ends);
    let mut spent = 0u64;
    let mut chunk = cur.len().div_ceil(2).max(1);
    loop {
        let mut i = 0;
        while i < cur.len() {
            let end = (i + chunk).min(cur.len());
            if end - i == cur.len() {
                // The empty set has an order.
                i = end;
                continue;
            }
            let rest: Vec<u32> = cur[..i].iter().chain(&cur[end..]).copied().collect();
            spent +=
                updates.len() as u64 + rest.iter().map(|&c| rules.all(c).len() as u64).sum::<u64>();
            if spent > work {
                return (cur, false);
            }
            match engine.run(updates.clone(), rest) {
                Solved::Sat(_) => i = end,
                Solved::Unsat {
                    updates: u,
                    clauses: c,
                } => {
                    // Needed elements before `i` are in every unsatisfiable subset, so they keep
                    // their positions.
                    debug_assert!(c.len() < cur.len());
                    updates = u;
                    cur = c;
                }
                Solved::Budget => return (cur, false),
            }
        }
        if chunk == 1 {
            return (cur, true);
        }
        chunk = chunk.div_ceil(2);
    }
}

/// The levels that a valid order fixes.
///
/// With `pos` from `order`, each clause (unless it holds both polarities of one update) keeps
/// these edges of its stringent rule:
/// 1. `N' = { u in N : pos(u) < min pos(P) }`; if not empty: `N' -> hub -> P`;
/// 2. else `P' = { w in P : pos(w) > max pos(N) }`; if not empty: `N -> hub -> P'`;
/// 3. else `argmin pos(N) -> hub -> argmax pos(P)`.
///
/// Every kept edge points forward in `order`, so the graph is acyclic, and each clause keeps an
/// `N` update before all its kept `P` updates, so every linear extension satisfies every rule.
/// The graph is layered as in [`crate::synthesize_levels`]: `level_of[u]` is one plus the
/// longest chain of updates forced after `u`, `levels[0]` comes first, ascending ids inside a
/// level. When `order` respects every stringent rule, rule 1 keeps all of them and the result is
/// that of [`crate::synthesize_levels`].
///
/// `order` must be a permutation of `0..num_updates` that satisfies every rule
/// ([`check_sequence`]); otherwise that check's error is returned.
pub fn levels_from_order(
    db: &ClauseDb,
    order: &[UpdateId],
    num_updates: usize,
) -> Result<Levels, CheckError> {
    check_sequence(db, order, num_updates)?;
    let n = num_updates;
    let m = db.len();
    let mut pos = vec![0u32; n];
    for (i, &u) in order.iter().enumerate() {
        pos[u as usize] = i as u32;
    }
    // Kept edges: `hubs_of[u]` lists the clauses whose hub `u` points to (CSR over updates),
    // `succ[c]` the updates clause `c`'s hub points to (CSR over clauses).
    let mut mark = vec![u32::MAX; n];
    let mut hub_count = vec![0u32; n + 1];
    let mut kept_n: Vec<u32> = Vec::new();
    let mut kept_n_start = vec![0u32; m + 1];
    let mut succ: Vec<u32> = Vec::new();
    let mut succ_start = vec![0u32; m + 1];
    for c in 0..m {
        let lits = db.clause(c);
        if !contradictory(lits, c as u32, &mut mark) {
            let mut min_n = (u32::MAX, 0);
            let mut max_n = 0;
            let mut min_p = u32::MAX;
            let mut max_p = (0, 0);
            for l in lits {
                let (u, p) = (l.update(), pos[l.update() as usize]);
                if l.is_negative() {
                    min_n = min_n.min((p, u));
                    max_n = max_n.max(p);
                } else {
                    min_p = min_p.min(p);
                    max_p = max_p.max((p, u));
                }
            }
            let ns = kept_n.len();
            let ps = succ.len();
            kept_n.extend(
                lits.iter()
                    .filter(|l| l.is_negative() && pos[l.update() as usize] < min_p)
                    .map(|l| l.update()),
            );
            if kept_n.len() > ns {
                succ.extend(lits.iter().filter(|l| l.is_positive()).map(|l| l.update()));
            } else {
                succ.extend(
                    lits.iter()
                        .filter(|l| l.is_positive() && pos[l.update() as usize] > max_n)
                        .map(|l| l.update()),
                );
                if succ.len() > ps {
                    kept_n.extend(lits.iter().filter(|l| l.is_negative()).map(|l| l.update()));
                } else {
                    kept_n.push(min_n.1);
                    succ.push(max_p.1);
                }
            }
            // Repeated literals would only repeat edges; drop them so that counts stay exact.
            let kn = &mut kept_n[ns..];
            kn.sort_unstable();
            let kl = dedup_len(kn);
            kept_n.truncate(ns + kl);
            let sp = &mut succ[ps..];
            sp.sort_unstable();
            let sl = dedup_len(sp);
            succ.truncate(ps + sl);
            for &u in &kept_n[ns..] {
                hub_count[u as usize + 1] += 1;
            }
        }
        kept_n_start[c + 1] = kept_n.len() as u32;
        succ_start[c + 1] = succ.len() as u32;
    }
    for i in 0..n {
        hub_count[i + 1] += hub_count[i];
    }
    let hstart = hub_count;
    let mut hfill = hstart[..n].to_vec();
    let mut hubs_of = vec![0u32; hstart[n] as usize];
    for c in 0..m {
        for &u in &kept_n[kept_n_start[c] as usize..kept_n_start[c + 1] as usize] {
            hubs_of[hfill[u as usize] as usize] = c as u32;
            hfill[u as usize] += 1;
        }
    }
    drop(hfill);

    // Longest chains, latest update first. All kept `P` updates of a hub come after all its kept
    // `N` updates, so a hub's value is final when its first `N` update is reached.
    const UNKNOWN: u32 = u32::MAX;
    let mut hub_val = vec![UNKNOWN; m];
    let mut val = vec![0u32; n];
    for &u in order.iter().rev() {
        let u = u as usize;
        let mut best = 0;
        for &c in &hubs_of[hstart[u] as usize..hstart[u + 1] as usize] {
            let c = c as usize;
            if hub_val[c] == UNKNOWN {
                hub_val[c] = succ[succ_start[c] as usize..succ_start[c + 1] as usize]
                    .iter()
                    .map(|&w| val[w as usize])
                    .max()
                    .expect("a kept hub has a successor");
            }
            best = best.max(hub_val[c]);
        }
        val[u] = best + 1;
    }
    let num_levels = val.iter().copied().max().unwrap_or(0) as usize;
    let mut levels = vec![Vec::new(); num_levels];
    for (u, &lv) in val.iter().enumerate() {
        levels[num_levels - lv as usize].push(u as UpdateId);
    }
    Ok(Levels {
        level_of: val,
        levels,
    })
}

/// Moves the distinct values of a sorted slice to its front; returns how many there are.
fn dedup_len(s: &mut [u32]) -> usize {
    if s.is_empty() {
        return 0;
    }
    let mut w = 1;
    for r in 1..s.len() {
        if s[r] != s[w - 1] {
            s[w] = s[r];
            w += 1;
        }
    }
    w
}
