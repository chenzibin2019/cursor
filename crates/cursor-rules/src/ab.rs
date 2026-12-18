//! Exact synthesis on the A-B rules (design.md, section 5): the fallback for rule sets whose
//! stringent rules are cyclic.
//!
//! An order of the updates is safe iff it satisfies the A-B rule `min pos(N) < max pos(P)` of
//! every clause. Deciding that is NP-complete in general, so the search is exact and exponential
//! in the worst case. First the stringent graph is decomposed into strongly connected
//! components, which settles every rule that is not internal to one component, and a greedy
//! order settles what it can. Then one of two searches goes on ([`AbSearch`]):
//!
//! [`AbSearch::Learn`], the default, searches without the solver: the greedy order is Kahn's
//! loop on the A-B rules, and at each dead end the updates that wait only for each other (a knot
//! of the waiting graph) give a new A-B rule that every safe order satisfies. The loop goes on
//! with it, until an order comes out or a learnt rule has no `P` side, which proves that there
//! is none; after `max_dead_ends` dead ends the solver takes the component over.
//!
//! [`AbSearch::Solver`] is a lazy SMT solver: a CDCL core (`crate::sat`) over the hub encoding,
//! with acyclicity of the chosen edges as the theory (`crate::acyclic`), which gets only the
//! rules that the current candidate order violates.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fmt;

use crate::acyclic::Acyclic;
use crate::clause::{ClauseDb, Lit, UpdateId};
use crate::sat::{self, Outcome, Solver};
use crate::synth::{check_sequence, contradictory, CheckError, Levels};

/// Options of the exact search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AbOptions {
    /// Stop after this many solver conflicts in total (under [`AbSearch::Solver`], or on the
    /// components that the learn search hands over); 0 means no limit. The bound is a count,
    /// not a time, so that the outcome does not depend on the machine. A conflict at decision
    /// level 0 completes a proof and is reported even when it is one beyond the limit.
    pub max_conflicts: u64,
    /// How an irreducible component is searched once its greedy order is stuck (by default the
    /// learn search).
    pub search: AbSearch,
    /// With [`AbSearch::Learn`]: dead ends per component before the solver takes over from the
    /// last candidate order; 0 means no limit. A count, like `max_conflicts`.
    pub max_dead_ends: u64,
    /// Most threads for a pass over the rules of a large input (from 2^18 literals on: building
    /// the rules, setting up a component's search, gathering the edges of the levels); 0 means
    /// the available parallelism. At most 8 are used, and the result is the same for any number.
    pub threads: usize,
}

/// How [`synthesize_ab`] searches an irreducible component whose greedy order is stuck. Both
/// are exact and give the same verdicts; the orders found and the rules named can differ.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AbSearch {
    /// The CDCL solver with the acyclicity theory, on the rules the candidate order violates
    /// (the paper's SMT fallback; `cursor synth --fallback-search solver`).
    Solver,
    /// The default: Kahn's loop on the A-B rules, learning an A-B rule at every dead end
    /// (design.md, section 5, "The learn search"); the solver takes over only when
    /// `max_dead_ends` runs out.
    #[default]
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
    /// the first one when an irreducible component is left; under the learn search one per dead
    /// end that is neither the proof nor the last one allowed, one per full order that breaks a
    /// rule not active yet (`learn_rounds`) and the first order of the mirrored direction
    /// (`mirrored`); and one per solver round that returns an order.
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
    /// Full orders of the learn search that broke a rule that was not active.
    pub learn_rounds: u64,
    /// Rules of the components that those orders broke, which the learn search then activated.
    pub activated_rules: u64,
    /// Components on which the learn search also ran its mirrored direction (the rules with `N`
    /// and `P` swapped, which order the updates from the last one), after 64 dead ends, or one
    /// per 4,096 literals of the component's rules when that is more.
    pub mirrored: u32,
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
    /// Learn search: rank the updates first by the unsatisfied learnt rules they satisfy, then
    /// by the reference order; off ranks by the reference order alone (a learnt rule then only
    /// blocks, like any other).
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
#[cfg_attr(test, derive(Debug, PartialEq))]
struct Rules {
    start: Vec<u32>,
    mid: Vec<u32>,
    upd: Vec<u32>,
    /// With at most [`MASK_UPDATES`] updates: per clause, its `N` (words 0 and 1) and its `P`
    /// (words 2 and 3) as sets of update ids; empty otherwise.
    masks: Vec<[u64; 4]>,
    /// Per update: the clauses with it in `N`, and in `P`.
    ncount: Vec<u32>,
    pcount: Vec<u32>,
    /// Most threads for a pass over these rules ([`AbOptions::threads`]; 0: the available
    /// parallelism).
    threads: usize,
}

/// Most updates for [`Rules::masks`].
const MASK_UPDATES: usize = 128;

/// Literals per thread of [`Rules::build`] on large inputs: below twice as many, one thread.
const PAR_LITS: usize = 1 << 17;

/// The threads to share a pass over `lits` literals: one below `2 * PAR_LITS`, otherwise one
/// per `PAR_LITS` literals, at most `cap` (0: the available parallelism) and 8.
fn par_threads(lits: usize, cap: usize) -> usize {
    #[cfg(test)]
    {
        let t = TEST_THREADS.with(|t| t.get());
        if t > 0 {
            return t;
        }
    }
    if lits < 2 * PAR_LITS || cap == 1 {
        return 1;
    }
    let cap = match cap {
        0 => std::thread::available_parallelism().map_or(1, |p| p.get()),
        c => c,
    };
    cap.min(lits / PAR_LITS).min(8)
}

#[cfg(test)]
thread_local! {
    /// Tests: when not 0, the number of threads of every pass that can use several, whatever
    /// its size.
    static TEST_THREADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `f` on `threads` consecutive parts of `0..len` of about the same size, each on its own thread
/// (the last on this one); the results in the order of the parts.
fn par_parts<T: Send>(
    len: usize,
    threads: usize,
    f: impl Fn(std::ops::Range<usize>) -> T + Sync,
) -> Vec<T> {
    let part = |t: usize| len * t / threads;
    let f = &f;
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads - 1)
            .map(|t| s.spawn(move || f(part(t)..part(t + 1))))
            .collect();
        let own = f(part(threads - 1)..len);
        let mut out: Vec<T> = handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect();
        out.push(own);
        out
    })
}

/// `f` on `threads` consecutive parts of `0..len` of about the same size, each with its part of
/// `out` (item `i` starts at `at(i)` there, `at(0) == 0` and `at(len) == out.len()`), each on its
/// own thread (the last on this one).
fn par_fill<T: Send>(
    len: usize,
    threads: usize,
    out: &mut [T],
    at: impl Fn(usize) -> usize,
    f: impl Fn(std::ops::Range<usize>, &mut [T]) + Sync,
) {
    let part = |t: usize| len * t / threads;
    let f = &f;
    std::thread::scope(|s| {
        let mut rest = out;
        let mut handles = Vec::with_capacity(threads - 1);
        for t in 0..threads {
            let r = part(t)..part(t + 1);
            let (chunk, tail) = std::mem::take(&mut rest).split_at_mut(at(r.end) - at(r.start));
            rest = tail;
            if t + 1 < threads {
                handles.push(s.spawn(move || f(r, chunk)));
            } else {
                f(r, chunk);
            }
        }
        for h in handles {
            h.join().unwrap_or_else(|e| std::panic::resume_unwind(e));
        }
    });
}

/// A usual clause (updates strictly increasing and below `n`, so no update twice, and both
/// sides not empty): its number of negative literals and, with `MASKS`, its `N` (words 0 and
/// 1) and `P` (words 2 and 3) as sets of updates. `None` for any other clause.
#[inline(always)]
fn usual<const MASKS: bool>(lits: &[Lit], n: usize) -> Option<(usize, [u64; 4])> {
    let (mut ok, mut prev, mut nn) = (true, -1i64, 0usize);
    let mut mk = [0u64; 4];
    for l in lits {
        let r = l.raw();
        let u = r >> 1;
        ok &= i64::from(u) > prev;
        prev = i64::from(u);
        nn += (r & 1) as usize;
        if MASKS {
            mk[((!r & 1) << 1 | (u >> 6) & 1) as usize] |= 1u64 << (u & 63);
        }
    }
    (ok && prev < n as i64 && nn > 0 && nn < lits.len()).then_some((nn, mk))
}

/// The sides of a usual clause with `nn` negative literals into `out`: its negative then its
/// positive literals' updates, in order; counted per literal (its raw value) in `count`.
#[inline(always)]
fn split_usual(lits: &[Lit], nn: usize, out: &mut [u32], count: &mut [u32]) {
    let (mut i_n, mut i_p) = (0, nn);
    for l in lits {
        let r = l.raw();
        count[r as usize] += 1;
        let neg = (r & 1) as usize;
        out[if neg == 1 { i_n } else { i_p }] = r >> 1;
        i_n += neg;
        i_p += 1 - neg;
    }
}

/// One thread's share of [`Rules::build_par`]: clauses `cs`, whose literals start at `l0`, into
/// their parts of `upd`, `mid` and `masks`. The counts per literal, or `None` at the first
/// clause that is not usual.
fn build_chunk<const MASKS: bool>(
    db: &ClauseDb,
    n: usize,
    cs: std::ops::Range<usize>,
    l0: usize,
    upd: &mut [u32],
    mid: &mut [u32],
    masks: &mut [[u64; 4]],
) -> Option<Vec<u32>> {
    let starts = db.starts();
    let mut count = vec![0u32; 2 * n];
    for (i, c) in cs.enumerate() {
        let lits = db.clause(c);
        let (nn, mk) = usual::<MASKS>(lits, n)?;
        let begin = starts[c] as usize - l0;
        split_usual(lits, nn, &mut upd[begin..begin + lits.len()], &mut count);
        mid[i] = starts[c] + nn as u32;
        if MASKS {
            masks[i] = mk;
        }
    }
    Some(count)
}

impl Rules {
    /// The rules of `db` over `n` updates; a pass over all of them uses at most `threads`
    /// threads (0: the available parallelism).
    fn build(db: &ClauseDb, n: usize, threads: usize) -> Result<Rules, AbError> {
        let par = par_threads(db.num_lits(), threads);
        let built = match par {
            1 => None,
            _ if n <= MASK_UPDATES => Self::build_par::<true>(db, n, par),
            _ => Self::build_par::<false>(db, n, par),
        };
        let mut rules = match built {
            Some(rules) => rules,
            None if n <= MASK_UPDATES => Self::build_with::<true>(db, n)?,
            None => Self::build_with::<false>(db, n)?,
        };
        rules.threads = threads;
        Ok(rules)
    }

    /// [`Rules::build_with`] on `threads` threads, each with a run of clauses of about the same
    /// number of literals, when every clause is usual: then each clause keeps all its literals,
    /// so its place in `upd` is its place in `db`, and the result is the same. `None` (and
    /// nothing kept) when some clause is not usual.
    fn build_par<const MASKS: bool>(db: &ClauseDb, n: usize, threads: usize) -> Option<Rules> {
        let m = db.len();
        let starts = db.starts();
        let total = db.num_lits();
        // The first clause of each thread: the first that starts at or after its share.
        let first: Vec<usize> = (0..=threads)
            .map(|t| match t {
                0 => 0,
                t if t == threads => m,
                t => starts.partition_point(|&s| (s as usize) < total * t / threads),
            })
            .collect();
        let mut upd = vec![0u32; total];
        let mut mid = vec![0u32; m];
        let mut masks = vec![[0u64; 4]; if MASKS { m } else { 0 }];
        let counts: Vec<Option<Vec<u32>>> = std::thread::scope(|s| {
            let (mut rest_u, mut rest_m, mut rest_k) = (&mut upd[..], &mut mid[..], &mut masks[..]);
            let mut handles = Vec::with_capacity(threads - 1);
            let mut own = None;
            for t in 0..threads {
                let (c0, c1) = (first[t], first[t + 1]);
                let l0 = starts[c0] as usize;
                let (u, r) = std::mem::take(&mut rest_u).split_at_mut(starts[c1] as usize - l0);
                rest_u = r;
                let (md, r) = std::mem::take(&mut rest_m).split_at_mut(c1 - c0);
                rest_m = r;
                let (mk, r) =
                    std::mem::take(&mut rest_k).split_at_mut(if MASKS { c1 - c0 } else { 0 });
                rest_k = r;
                let mut work = move || build_chunk::<MASKS>(db, n, c0..c1, l0, u, md, mk);
                if t + 1 < threads {
                    handles.push(s.spawn(work));
                } else {
                    own = Some(work());
                }
            }
            let mut counts: Vec<Option<Vec<u32>>> = handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
                .collect();
            counts.extend(own);
            counts
        });
        let mut count = vec![0u32; 2 * n];
        for c in counts {
            for (a, b) in count.iter_mut().zip(c?) {
                *a += b;
            }
        }
        Some(Rules {
            start: starts.to_vec(),
            mid,
            upd,
            masks,
            ncount: count.iter().skip(1).step_by(2).copied().collect(),
            pcount: count.iter().step_by(2).copied().collect(),
            threads: 0,
        })
    }

    /// [`Rules::build`], with the masks when `MASKS`.
    fn build_with<const MASKS: bool>(db: &ClauseDb, n: usize) -> Result<Rules, AbError> {
        let m = db.len();
        let mut start = Vec::with_capacity(m + 1);
        let mut mid = Vec::with_capacity(m);
        let mut upd = Vec::with_capacity(db.num_lits());
        // Per update: the last clause that named it (`c + 1`, 0 for none) above the low two
        // bits, which say that the clause has it positive (1) and negative (2).
        let mut mark = vec![0u64; n];
        let mut masks = Vec::with_capacity(if MASKS { m } else { 0 });
        // Per literal (its raw value `u << 1 | negative`): the clauses that hold it, so the
        // clauses with `u` in `P` at `2 * u` and those with it in `N` at `2 * u + 1`.
        let mut count = vec![0u32; 2 * n];
        // The distinct `P` updates of the current clause, in order of first occurrence.
        let mut pbuf: Vec<u32> = Vec::new();
        start.push(0);
        // Validation in the order of `synthesize_levels`, so both report the same clause.
        for c in 0..m {
            let lits = db.clause(c);
            let begin = upd.len();
            // The usual clause: its sides are its negative and its positive literals, in
            // order.
            if let Some((nn, mk)) = usual::<MASKS>(lits, n) {
                upd.resize(begin + lits.len(), 0);
                split_usual(lits, nn, &mut upd[begin..], &mut count);
                if MASKS {
                    masks.push(mk);
                }
                mid.push((begin + nn) as u32);
                start.push(upd.len() as u32);
                continue;
            }
            let stamp = (c as u64 + 1) << 2;
            pbuf.clear();
            let mut both = false;
            let mut mk = [0u64; 4];
            for l in lits {
                let u = l.update() as usize;
                if u >= n {
                    return Err(AbError::UpdateOutOfRange {
                        clause: c,
                        update: l.update(),
                    });
                }
                let bit = 1 + u64::from(l.is_negative());
                let mm = &mut mark[u];
                if *mm & !3 != stamp {
                    *mm = stamp;
                }
                if *mm & bit == 0 {
                    both |= *mm != stamp;
                    *mm |= bit;
                    let b = 1u64 << (u & 63);
                    let w = (u >> 6) & 1;
                    if bit == 2 {
                        upd.push(u as u32);
                        count[2 * u + 1] += 1;
                        mk[w] |= b;
                    } else {
                        pbuf.push(u as u32);
                        count[2 * u] += 1;
                        mk[2 + w] |= b;
                    }
                }
            }
            if pbuf.is_empty() || upd.len() == begin {
                return Err(AbError::Malformed { clause: c });
            }
            if both {
                // Contradictory: never true, so ignored.
                for &u in &upd[begin..] {
                    count[2 * u as usize + 1] -= 1;
                }
                for &w in &pbuf {
                    count[2 * w as usize] -= 1;
                }
                mk = [0; 4];
                upd.truncate(begin);
                mid.push(begin as u32);
            } else {
                mid.push(upd.len() as u32);
                upd.extend_from_slice(&pbuf);
            }
            if MASKS {
                masks.push(mk);
            }
            start.push(upd.len() as u32);
        }
        Ok(Rules {
            start,
            mid,
            upd,
            masks,
            ncount: count.iter().skip(1).step_by(2).copied().collect(),
            pcount: count.iter().step_by(2).copied().collect(),
            threads: 0,
        })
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
/// Buffers of [`tarjan`]; `comp` holds its result.
#[derive(Default)]
struct TarjanBuf {
    index: Vec<u32>,
    low: Vec<u32>,
    comp: Vec<u32>,
    stack: Vec<u32>,
    call: Vec<(u32, u32)>,
}

fn tarjan(num: usize, offsets: &[u32], targets: &[u32], b: &mut TarjanBuf) -> u32 {
    const UNSEEN: u32 = u32::MAX;
    let TarjanBuf {
        index,
        low,
        comp,
        stack,
        call,
    } = b;
    index.clear();
    index.resize(num, UNSEEN);
    low.clear();
    low.resize(num, 0);
    comp.clear();
    comp.resize(num, UNSEEN);
    stack.clear();
    call.clear();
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
    count
}

/// The clauses of a subproblem that hold each of its updates in `N`, and in `P` (local clause
/// indices, ascending; CSR over local update ids), each side built when first needed and only
/// over the clauses not yet satisfied then.
#[derive(Default)]
struct Occ {
    nstart: Vec<u32>,
    nlist: Vec<u32>,
    pstart: Vec<u32>,
    plist: Vec<u32>,
}

impl Occ {
    /// Builds one side (`N` if `neg`) over the clauses not in `sat`, which hold each update `u`
    /// on that side `deg[u]` times.
    #[allow(clippy::too_many_arguments)]
    fn build(
        &mut self,
        rules: &Rules,
        loc: &[u32],
        updates: &[u32],
        clauses: &[u32],
        sat: &[bool],
        deg: &[u32],
        neg: bool,
    ) {
        let k = updates.len();
        let mut start = vec![0u32; k + 1];
        for (i, &u) in updates.iter().enumerate() {
            start[i + 1] = start[i] + deg[u as usize];
        }
        let mut fill = start[..k].to_vec();
        let mut list = vec![0u32; start[k] as usize];
        for (j, &c) in clauses.iter().enumerate() {
            if sat[j] {
                continue;
            }
            for &u in if neg { rules.neg(c) } else { rules.pos(c) } {
                let i = loc[u as usize] as usize;
                list[fill[i] as usize] = j as u32;
                fill[i] += 1;
            }
        }
        debug_assert!((0..k).all(|i| fill[i] == start[i + 1]));
        if neg {
            self.nstart = start;
            self.nlist = list;
        } else {
            self.pstart = start;
            self.plist = list;
        }
    }

    fn nocc(&self, i: usize) -> &[u32] {
        &self.nlist[self.nstart[i] as usize..self.nstart[i + 1] as usize]
    }

    fn pocc(&self, i: usize) -> &[u32] {
        &self.plist[self.pstart[i] as usize..self.pstart[i + 1] as usize]
    }
}

/// The set bits of a two-word mask, ascending.
fn bits2(m: [u64; 2]) -> impl Iterator<Item = usize> {
    (0..2).flat_map(move |w| {
        let mut b = m[w];
        std::iter::from_fn(move || {
            if b == 0 {
                return None;
            }
            let i = b.trailing_zeros() as usize;
            b &= b - 1;
            Some(w * 64 + i)
        })
    })
}

/// Whether the stringent graph of the clauses not in `sat` is strongly connected on the updates
/// `rest` (at least two, and all the updates of those clauses), with [`Rules::masks`]. Then it
/// is one component with every update of `rest` and every hub (each has an update of `rest`
/// before and after it), which is what [`tarjan_stringent`] finds then.
fn strongly_connected(rules: &Rules, clauses: &[u32], sat: &[bool], rest: [u64; 2]) -> bool {
    // Update edges `u -> w` (some clause has `u` in `N` and `w` in `P`), gathered from the
    // shorter side of each clause: `fwd[u]` from `N`, `bwd[w]` from `P`.
    let mut fwd = [[0u64; 2]; MASK_UPDATES];
    let mut bwd = [[0u64; 2]; MASK_UPDATES];
    for (j, &c) in clauses.iter().enumerate() {
        if sat[j] {
            continue;
        }
        let m = rules.masks[c as usize];
        // The sides' sizes from the offsets: the baseline target has no population count.
        let c = c as usize;
        let (nn, pp) = (
            rules.mid[c] - rules.start[c],
            rules.start[c + 1] - rules.mid[c],
        );
        if nn <= pp {
            for u in bits2([m[0], m[1]]) {
                fwd[u][0] |= m[2];
                fwd[u][1] |= m[3];
            }
        } else {
            for w in bits2([m[2], m[3]]) {
                bwd[w][0] |= m[0];
                bwd[w][1] |= m[1];
            }
        }
    }
    let (f0, b0) = (fwd, bwd);
    for (u, row) in f0.iter().enumerate() {
        for w in bits2(*row) {
            bwd[w][u >> 6] |= 1 << (u & 63);
        }
    }
    for (w, row) in b0.iter().enumerate() {
        for u in bits2(*row) {
            fwd[u][w >> 6] |= 1 << (w & 63);
        }
    }
    let r0 = bits2(rest).next().expect("rest is not empty");
    let reach = |g: &[[u64; 2]; MASK_UPDATES]| {
        let mut seen = [0u64; 2];
        seen[r0 >> 6] |= 1 << (r0 & 63);
        let mut frontier = seen;
        while frontier != [0, 0] {
            let mut next = [0u64; 2];
            for u in bits2(frontier) {
                next[0] |= g[u][0];
                next[1] |= g[u][1];
            }
            next[0] &= !seen[0];
            next[1] &= !seen[1];
            seen[0] |= next[0];
            seen[1] |= next[1];
            frontier = next;
        }
        seen
    };
    let covers = |s: [u64; 2]| s[0] & rest[0] == rest[0] && s[1] & rest[1] == rest[1];
    covers(reach(&fwd)) && covers(reach(&bwd))
}

/// Components of [`tarjan_stringent`]: per node, its component (`u32::MAX` for a node left
/// out), how many there are, and per clause whether it has an update outside the component of
/// its hub.
struct Comps {
    comp: Vec<u32>,
    count: u32,
    external: Vec<bool>,
}

/// [`tarjan`] on the stringent graph of a subproblem without building it: update `i` (local id)
/// is node `i` and points to the hubs of the clauses in `occ.nocc(i)`, the hub of clause `j` is
/// node `k + j` and points to the updates of its `P`, in the order of the rules. Updates in
/// `removed` and clauses in `sat` are left out. The traversal is that of [`tarjan`] on the
/// graph of what is left, numbered in the same relative order, so the components and their
/// ids are the same.
///
/// It also finds the clauses with an update outside the component of their hub, without a
/// pass of its own: every edge between an update and a hub is looked at once, from its tail,
/// and the two ends are in different components exactly when the head is already in a
/// finished component then, or when the head was entered by that edge and its component is
/// finished when it returns (a head still on the stack is in the component of the tail).
fn tarjan_stringent(
    rules: &Rules,
    loc: &[u32],
    clauses: &[u32],
    occ: &Occ,
    removed: &[bool],
    sat: &[bool],
) -> Comps {
    // Per node: not seen yet, its (1-based) index while on the stack, or done (in a finished
    // component, or left out).
    const UNSEEN: u32 = 0;
    const DONE: u32 = u32::MAX;
    struct Frame {
        v: u32,
        idx: u32,
        low: u32,
        pos: u32,
        end: u32,
    }
    let k = removed.len();
    let m = clauses.len();
    let mut ust: Vec<u32> = removed
        .iter()
        .map(|&r| if r { DONE } else { UNSEEN })
        .collect();
    let mut hst: Vec<u32> = sat.iter().map(|&s| if s { DONE } else { UNSEEN }).collect();
    let mut external = vec![false; m];
    let mut comp = vec![u32::MAX; k + m];
    let mut stack: Vec<u32> = Vec::new();
    let mut call: Vec<Frame> = Vec::new();
    let mut next = 1u32;
    let mut count = 0u32;
    let (upd, nlist) = (&rules.upd, &occ.nlist);
    let frame = |v: usize, idx: u32| -> Frame {
        let (pos, end) = if v < k {
            (occ.nstart[v], occ.nstart[v + 1])
        } else {
            let c = clauses[v - k] as usize;
            (rules.mid[c], rules.start[c + 1])
        };
        Frame {
            v: v as u32,
            idx,
            low: idx,
            pos,
            end,
        }
    };
    for root in 0..k + m {
        let state = if root < k { ust[root] } else { hst[root - k] };
        if state != UNSEEN {
            continue;
        }
        if root < k {
            ust[root] = next;
        } else {
            hst[root - k] = next;
        }
        stack.push(root as u32);
        call.push(frame(root, next));
        next += 1;
        while let Some(top) = call.last_mut() {
            let v = top.v as usize;
            let (mut pos, end, mut lo) = (top.pos as usize, top.end as usize, top.low);
            let mut child = usize::MAX;
            let mut call_hub = None;
            if v < k {
                while pos < end {
                    let j = nlist[pos] as usize;
                    pos += 1;
                    let r = hst[j];
                    if r != UNSEEN {
                        lo = lo.min(r);
                        external[j] |= r == DONE;
                        continue;
                    }
                    // Visit hub `j` here, and give it a frame of its own only if one of its
                    // updates is not seen yet.
                    let idx = next;
                    next += 1;
                    let c = clauses[j] as usize;
                    let (mut hp, he) = (rules.mid[c] as usize, rules.start[c + 1] as usize);
                    let (mut hl, mut out) = (idx, false);
                    let mut unseen = false;
                    while hp < he {
                        let r = ust[loc[upd[hp] as usize] as usize];
                        if r == UNSEEN {
                            unseen = true;
                            break;
                        }
                        hl = hl.min(r);
                        out |= r == DONE;
                        hp += 1;
                    }
                    external[j] |= out;
                    if unseen {
                        hst[j] = idx;
                        stack.push((k + j) as u32);
                        child = usize::MAX - 1;
                        call_hub = Some(Frame {
                            v: (k + j) as u32,
                            idx,
                            low: hl,
                            pos: hp as u32,
                            end: he as u32,
                        });
                        break;
                    }
                    if hl == idx {
                        // A component of its own, which `v` is not in.
                        comp[k + j] = count;
                        count += 1;
                        hst[j] = DONE;
                        external[j] = true;
                    } else {
                        hst[j] = idx;
                        stack.push((k + j) as u32);
                        lo = lo.min(hl);
                    }
                }
            } else {
                let mut out = false;
                while pos < end {
                    let w = loc[upd[pos] as usize] as usize;
                    pos += 1;
                    let r = ust[w];
                    if r == UNSEEN {
                        child = w;
                        break;
                    }
                    lo = lo.min(r);
                    out |= r == DONE;
                }
                external[v - k] |= out;
            }
            top.pos = pos as u32;
            top.low = lo;
            if let Some(f) = call_hub.take() {
                call.push(f);
                continue;
            }
            if child != usize::MAX {
                if child < k {
                    ust[child] = next;
                } else {
                    hst[child - k] = next;
                }
                stack.push(child as u32);
                call.push(frame(child, next));
                next += 1;
                continue;
            }
            let f = call.pop().expect("a frame is on the call stack");
            if let Some(p) = call.last_mut() {
                p.low = p.low.min(f.low);
            }
            if f.low == f.idx {
                loop {
                    let w = stack.pop().expect("v is on the stack") as usize;
                    comp[w] = count;
                    if w < k {
                        ust[w] = DONE;
                    } else {
                        hst[w - k] = DONE;
                    }
                    if w == v {
                        break;
                    }
                }
                count += 1;
                // The edge that entered `v` joins two components.
                if let Some(p) = call.last() {
                    let hub = if v >= k { v } else { p.v as usize };
                    external[hub - k] = true;
                }
            }
        }
    }
    Comps {
        comp,
        count,
        external,
    }
}

/// Transposes a 64 x 64 bit matrix in place: bit `c` of row `r` goes to bit `r` of row `c`.
fn transpose64(a: &mut [u64; 64]) {
    let mut s = 32;
    let mut m: u64 = 0x0000_0000_FFFF_FFFF;
    while s != 0 {
        // Rows `r` and `r + s` with `r & s == 0`: swap the columns `c & s != 0` of row `r` with
        // the columns `c & s == 0` of row `r + s`. The rows come in blocks of `2 * s`, the
        // first half against the second, which the compiler can do several rows at a time.
        for block in a.chunks_exact_mut(2 * s) {
            let (lo, hi) = block.split_at_mut(s);
            for (x, y) in lo.iter_mut().zip(hi.iter_mut()) {
                let t = ((*x >> s) ^ *y) & m;
                *y ^= t;
                *x ^= t << s;
            }
        }
        s >>= 1;
        m ^= m << s;
    }
}

/// The hubs that each update has in its `N`, as bitsets over the local clause indices: row `u`
/// (global update id) is `rows[u * words..(u + 1) * words]`, `words` the second value. Built
/// from [`Rules::masks`] by transposing blocks of 64 clauses, or bit by bit when the `N` sides
/// are short. Satisfied clauses may be in it.
fn n_rows(rules: &Rules, clauses: &[u32]) -> (Vec<u64>, usize) {
    let mc = clauses.len();
    let words = mc.div_ceil(64);
    let mut rows = vec![0u64; MASK_UPDATES * words];
    let total: usize = clauses
        .iter()
        .map(|&c| (rules.mid[c as usize] - rules.start[c as usize]) as usize)
        .sum();
    // A block transpose costs about 36 operations per clause, a bit about 4.
    if total * 4 < mc * 36 {
        for (j, &c) in clauses.iter().enumerate() {
            let (w, b) = (j >> 6, 1u64 << (j & 63));
            for &u in rules.neg(c) {
                rows[u as usize * words + w] |= b;
            }
        }
    } else {
        let mut a = [0u64; 64];
        for w in 0..words {
            let block = &clauses[w * 64..mc.min(w * 64 + 64)];
            for half in 0..2 {
                for (r, &c) in block.iter().enumerate() {
                    a[r] = rules.masks[c as usize][half];
                }
                a[block.len()..].fill(0);
                transpose64(&mut a);
                for (i, &x) in a.iter().enumerate() {
                    rows[(half * 64 + i) * words + w] = x;
                }
            }
        }
    }
    (rows, words)
}

/// The components of the updates of [`tarjan_stringent`], with [`Rules::masks`]: the same
/// depth-first search, with each update's hubs as a bitset, so that a hub that finds no new
/// update costs a few mask operations instead of a look at each of its updates. Returns each
/// update's component (`u32::MAX` if removed), numbered in the order in which
/// `tarjan_stringent` finishes the components that hold an update, and their number. (Its other
/// components are single hubs.)
///
/// Only the updates are kept on the stack. A hub matters to the low values only through its
/// index, while it would be on the stack (from its visit until its component is done): the low
/// value of update `v` is the smallest index among the nodes on the stack that it, its hubs and
/// its descendants reach. A node on the stack with an index below `v`'s stays there until `v`
/// is done (its component's root is an ancestor of `v`), and one above cannot lower `v`'s low
/// value, so the hubs and updates that `v` meets on the stack are taken into account when `v`
/// is done: the earliest hub on the stack with `v` in its `N` (`first`, kept as hubs are
/// visited and components finished), and the updates on the stack in the `P` of the hubs that
/// `v` visited and that found no new update (`acc`). Once no hub reaches an update not seen
/// yet, the hubs left come after every update of the tree and only add to `acc`.
fn tarjan_masks(
    rules: &Rules,
    loc: &[u32],
    updates: &[u32],
    clauses: &[u32],
    removed: &[bool],
    sat: &[bool],
) -> (Vec<u32>, u32) {
    const UNSEEN: u32 = 0;
    const DONE: u32 = u32::MAX;
    const UNSET: u32 = u32::MAX;
    struct Frame {
        /// Update `v`, or the hub of clause `v - k`.
        v: u32,
        idx: u32,
        low: u32,
        /// The next hub (bit of the row) of an update, the next `P` literal of a hub.
        pos: u32,
        end: u32,
        acc: [u64; 2],
    }
    let bit = |u: u32| -> (usize, u64) { ((u >> 6) as usize, 1u64 << (u & 63)) };
    let k = removed.len();
    let mc = clauses.len();
    let mut ust: Vec<u32> = removed
        .iter()
        .map(|&r| if r { DONE } else { UNSEEN })
        .collect();
    // Global update bits: not seen yet, and on the stack.
    let mut unseen = [0u64; 2];
    for (i, &u) in updates.iter().enumerate() {
        if !removed[i] {
            let (w, b) = bit(u);
            unseen[w] |= b;
        }
    }
    let mut onstack = [0u64; 2];
    // Per update (local id): the index of the earliest hub on the stack with it in `N`; the
    // updates without one (global bits); and the log of the settings, by index.
    let mut first = vec![UNSET; k];
    let mut unset = unseen;
    let mut log: Vec<(u32, u32)> = Vec::new();
    let mut ucomp = vec![u32::MAX; k];
    let mut ucount = 0u32;
    let mut stack: Vec<u32> = Vec::new();
    let mut call: Vec<Frame> = Vec::new();
    let mut next = 1u32;
    let upd = &rules.upd;
    let masks = &rules.masks;
    // Each update's hubs, and the hubs not seen yet, as bitsets over the clauses: an update's
    // frame looks at the hubs not seen yet from its position on, ascending, as in the clause
    // order of its occurrences.
    let (rows, words) = n_rows(rules, clauses);
    let mut hunseen = vec![0u64; words];
    // The updates in some `P`: the others are reached by no hub (only as roots).
    let mut inp = [0u64; 2];
    for (j, &s) in sat.iter().enumerate() {
        if !s {
            hunseen[j >> 6] |= 1 << (j & 63);
            let mk = &masks[clauses[j] as usize];
            inp[0] |= mk[2];
            inp[1] |= mk[3];
        }
    }
    // A hub visited with index `idx`: the earliest on the stack for the updates of its `N`
    // that had none.
    let visit_hub = |mk: &[u64; 4],
                     idx: u32,
                     first: &mut [u32],
                     unset: &mut [u64; 2],
                     log: &mut Vec<(u32, u32)>| {
        for w in 0..2 {
            let mut x = mk[w] & unset[w];
            unset[w] &= !x;
            while x != 0 {
                let u = (w * 64) as u32 + x.trailing_zeros();
                x &= x - 1;
                let i = loc[u as usize];
                first[i as usize] = idx;
                log.push((idx, i));
            }
        }
    };
    for root in 0..k {
        if ust[root] != UNSEEN {
            continue;
        }
        let mut child = root;
        loop {
            if child != usize::MAX {
                // Visit update `child`.
                ust[child] = next;
                let (w, b) = bit(updates[child]);
                unseen[w] &= !b;
                onstack[w] |= b;
                stack.push(child as u32);
                call.push(Frame {
                    v: child as u32,
                    idx: next,
                    low: next,
                    pos: 0,
                    end: mc as u32,
                    acc: [0; 2],
                });
                next += 1;
            }
            child = usize::MAX;
            let Some(top) = call.last_mut() else {
                break;
            };
            let v = top.v as usize;
            let mut pos = top.pos as usize;
            let mut call_hub = None;
            if v < k {
                let mut acc = top.acc;
                // `acc` can lower the low value only below the earliest update on the stack.
                let bottom = stack[0];
                let (bw, bb) = bit(updates[bottom as usize]);
                let mut full = bottom as usize == v || acc[bw] & bb != 0;
                let row = &rows[updates[v] as usize * words..][..words];
                while pos < mc {
                    let w = pos >> 6;
                    let x = row[w] & hunseen[w] & (!0u64 << (pos & 63));
                    if x == 0 {
                        pos = (w + 1) << 6;
                        continue;
                    }
                    if unseen[0] & inp[0] == 0 && unseen[1] & inp[1] == 0 {
                        // No hub reaches a new update any more: the hubs left come after every
                        // update of this tree, and the next tree starts on an empty stack.
                        hunseen[w] &= !x;
                        let mut y = x;
                        while y != 0 && !full {
                            let j = (w << 6) + y.trailing_zeros() as usize;
                            y &= y - 1;
                            let mk = &masks[clauses[j] as usize];
                            acc[0] |= mk[2];
                            acc[1] |= mk[3];
                            full = acc[bw] & bb != 0;
                        }
                        pos = (w + 1) << 6;
                        continue;
                    }
                    let j = (w << 6) + x.trailing_zeros() as usize;
                    pos = j + 1;
                    hunseen[w] &= !(1 << (j & 63));
                    let idx = next;
                    next += 1;
                    let mk = &masks[clauses[j] as usize];
                    if (mk[2] & unseen[0]) | (mk[3] & unseen[1]) != 0 {
                        // A new update: a frame of its own, from its first new update (the
                        // updates before it are on the stack or done, in the order of `P`).
                        let c = clauses[j] as usize;
                        let (mut hp, he) = (rules.mid[c] as usize, rules.start[c + 1] as usize);
                        let mut hl = idx;
                        loop {
                            let r = ust[loc[upd[hp] as usize] as usize];
                            if r == UNSEEN {
                                break;
                            }
                            hl = hl.min(r);
                            hp += 1;
                        }
                        visit_hub(mk, idx, &mut first, &mut unset, &mut log);
                        call_hub = Some(Frame {
                            v: (k + j) as u32,
                            idx,
                            low: hl,
                            pos: hp as u32,
                            end: he as u32,
                            acc: [0; 2],
                        });
                        break;
                    }
                    if (mk[2] & onstack[0]) | (mk[3] & onstack[1]) != 0 {
                        visit_hub(mk, idx, &mut first, &mut unset, &mut log);
                        acc[0] |= mk[2];
                        acc[1] |= mk[3];
                        full |= acc[bw] & bb != 0;
                    }
                    // Otherwise every update of its `P` is done: a component of its own.
                }
                top.acc = acc;
            } else {
                let (mut lo, end) = (top.low, top.end as usize);
                while pos < end {
                    let w = loc[upd[pos] as usize] as usize;
                    pos += 1;
                    let r = ust[w];
                    if r == UNSEEN {
                        child = w;
                        break;
                    }
                    lo = lo.min(r);
                }
                top.low = lo;
            }
            top.pos = pos as u32;
            if let Some(f) = call_hub.take() {
                call.push(f);
                continue;
            }
            if child != usize::MAX {
                continue;
            }
            let mut f = call.pop().expect("a frame is on the call stack");
            if v < k {
                // The hubs and updates on the stack that `v` met (see above).
                f.low = f.low.min(first[v]);
                for (w, (&a, &o)) in f.acc.iter().zip(&onstack).enumerate() {
                    let mut x = a & o;
                    while x != 0 {
                        let u = (w * 64) as u32 + x.trailing_zeros();
                        x &= x - 1;
                        f.low = f.low.min(ust[loc[u as usize] as usize]);
                    }
                }
            }
            if let Some(p) = call.last_mut() {
                p.low = p.low.min(f.low);
            }
            if f.low == f.idx {
                // The component of `v`: the nodes with an index from `f.idx` on.
                let mut has_update = false;
                while let Some(&w) = stack.last() {
                    if ust[w as usize] < f.idx {
                        break;
                    }
                    stack.pop();
                    ust[w as usize] = DONE;
                    ucomp[w as usize] = ucount;
                    let (wd, b) = bit(updates[w as usize]);
                    onstack[wd] &= !b;
                    has_update = true;
                }
                if has_update {
                    ucount += 1;
                }
                while let Some(&(idx, i)) = log.last() {
                    if idx < f.idx {
                        break;
                    }
                    log.pop();
                    first[i as usize] = UNSET;
                    let (w, b) = bit(updates[i as usize]);
                    unset[w] |= b;
                }
            }
        }
    }
    (ucomp, ucount)
}

/// The components of a subproblem's stringent graph that hold an update, from
/// [`tarjan_stringent`], numbered in the order in which it finishes them: their number, each
/// update's (local id; `u32::MAX` if removed), each clause's hub's (`u32::MAX` for a hub that is
/// a component alone, or a satisfied clause), and per clause whether an update of its rule is
/// in another component than its hub (meaningless for a satisfied clause).
fn stringent_comps(
    rules: &Rules,
    loc: &[u32],
    clauses: &[u32],
    occ: &Occ,
    removed: &[bool],
    sat: &[bool],
) -> (usize, Vec<u32>, Vec<u32>, Vec<bool>) {
    let k = removed.len();
    let comps = tarjan_stringent(rules, loc, clauses, occ, removed, sat);
    let mut remap = vec![u32::MAX; comps.count as usize];
    for i in 0..k {
        if comps.comp[i] != u32::MAX {
            remap[comps.comp[i] as usize] = 0;
        }
    }
    let mut count = 0u32;
    for r in remap.iter_mut() {
        if *r == 0 {
            *r = count;
            count += 1;
        }
    }
    let at = |c: u32| if c == u32::MAX { c } else { remap[c as usize] };
    let ucomp: Vec<u32> = comps.comp[..k].iter().map(|&c| at(c)).collect();
    let hcomp: Vec<u32> = comps.comp[k..].iter().map(|&c| at(c)).collect();
    (count as usize, ucomp, hcomp, comps.external)
}

/// The hubs' components of [`stringent_comps`] from the updates' ones (`ucomp`, `count` of
/// them, from [`tarjan_masks`]), with [`Rules::masks`]. A hub is in the component of its `N`
/// updates that also holds one of its `P` updates (a cycle through it), if any; its rule is
/// external when that component does not hold all its updates.
fn hub_comps(
    rules: &Rules,
    loc: &[u32],
    updates: &[u32],
    clauses: &[u32],
    sat: &[bool],
    ucomp: &[u32],
    count: u32,
) -> (Vec<u32>, Vec<bool>) {
    let mc = clauses.len();
    let mut cm = vec![[0u64; 2]; count as usize];
    for (i, &c) in ucomp.iter().enumerate() {
        if c != u32::MAX {
            let u = updates[i];
            cm[c as usize][(u >> 6) as usize] |= 1 << (u & 63);
        }
    }
    let mut hcomp = vec![u32::MAX; mc];
    let mut external = vec![false; mc];
    for j in 0..mc {
        if sat[j] {
            continue;
        }
        let mk = &rules.masks[clauses[j] as usize];
        let mut rest = [mk[0], mk[1]];
        let mut h = u32::MAX;
        while rest != [0, 0] {
            let w = usize::from(rest[0] == 0);
            let u = (w * 64) as u32 + rest[w].trailing_zeros();
            let c = ucomp[loc[u as usize] as usize];
            let m = cm[c as usize];
            if (mk[2] & m[0]) | (mk[3] & m[1]) != 0 {
                h = c;
                break;
            }
            rest[0] &= !m[0];
            rest[1] &= !m[1];
        }
        hcomp[j] = h;
        external[j] = h == u32::MAX || {
            let m = cm[h as usize];
            ((mk[0] | mk[2]) & !m[0]) | ((mk[1] | mk[3]) & !m[1]) != 0
        };
    }
    (hcomp, external)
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
    /// Buffers of the learn search, kept across components (and the shrink's attempts).
    scratch: Scratch,
    spare: Vec<Active>,
    /// Per update (global id): the clauses of its pending subproblem not yet satisfied with it
    /// in `N`, and in `P`.
    ndeg: Vec<u32>,
    pdeg: Vec<u32>,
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
            scratch: Scratch::default(),
            spare: Vec::new(),
            ndeg: vec![0; n],
            pdeg: vec![0; n],
        }
    }

    /// Orders `updates` under `clauses` (all of whose updates are in `updates`; `full`: every
    /// update and every active clause).
    fn run(&mut self, updates: Vec<u32>, clauses: Vec<u32>, full: bool) -> Solved {
        let rules = self.rules;
        if full {
            self.ndeg.copy_from_slice(&rules.ncount);
            self.pdeg.copy_from_slice(&rules.pcount);
        } else {
            for &u in &updates {
                self.ndeg[u as usize] = 0;
                self.pdeg[u as usize] = 0;
            }
            for &c in &clauses {
                for &u in rules.neg(c) {
                    self.ndeg[u as usize] += 1;
                }
                for &w in rules.pos(c) {
                    self.pdeg[w as usize] += 1;
                }
            }
        }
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
        let rules = self.rules;
        let k = updates.len();
        let mc = clauses.len();
        for (i, &u) in updates.iter().enumerate() {
            self.loc[u as usize] = i as u32;
        }
        // Occurrences of each update (built when needed), peeled updates, satisfied clauses.
        let mut occ = Occ::default();
        let mut removed = vec![false; k];
        let mut sat = vec![false; mc];
        let (head, tail) = if depth > 1 {
            self.peel(&updates, &clauses, &mut occ, &mut removed, &mut sat)
        } else {
            (Vec::new(), Vec::new())
        };
        let left = sat.iter().filter(|&&s| !s).count();
        self.stats.settled_rules += (mc - left) as u64;
        if depth > 1 && !rules.masks.is_empty() {
            let mut rest = [0u64; 2];
            for (i, &u) in updates.iter().enumerate() {
                if !removed[i] {
                    rest[(u >> 6) as usize] |= 1 << (u & 63);
                }
            }
            if rest[0].count_ones() + rest[1].count_ones() >= 2
                && strongly_connected(rules, &clauses, &sat, rest)
            {
                // One component with every update and hub left, all internal: what the
                // general path below finds then, without the search for components.
                let ups: Vec<u32> = (0..k)
                    .filter(|&i| !removed[i])
                    .map(|i| updates[i])
                    .collect();
                let internal: Vec<u32> = (0..mc).filter(|&j| !sat[j]).map(|j| clauses[j]).collect();
                let mut items = Vec::new();
                if !head.is_empty() {
                    items.push(Item::Emit(head));
                }
                items.push(Item::Solve {
                    updates: ups,
                    clauses: internal,
                });
                if !tail.is_empty() {
                    items.push(Item::Emit(tail));
                }
                stack.extend(items.into_iter().rev());
                return;
            }
        }
        // The stringent graph `N -> hub -> P` of what is left: peeled updates and satisfied
        // clauses are not in it, and the others keep their relative order, so the components
        // and their order are those of the graph on what is left alone.
        let (count, ucomp, hcomp, external) = if rules.masks.is_empty() {
            if occ.nstart.is_empty() {
                occ.build(rules, &self.loc, &updates, &clauses, &sat, &self.ndeg, true);
            }
            stringent_comps(rules, &self.loc, &clauses, &occ, &removed, &sat)
        } else {
            let (ucomp, count) = tarjan_masks(rules, &self.loc, &updates, &clauses, &removed, &sat);
            let (hcomp, external) =
                hub_comps(rules, &self.loc, &updates, &clauses, &sat, &ucomp, count);
            (count as usize, ucomp, hcomp, external)
        };

        // Members of each component: updates ascending, then hubs ascending.
        let csr = |of: &[u32]| {
            let mut start = vec![0u32; count + 1];
            for &c in of {
                if c != u32::MAX {
                    start[c as usize + 1] += 1;
                }
            }
            for i in 0..count {
                start[i + 1] += start[i];
            }
            let mut fill = start[..count].to_vec();
            let mut list = vec![0u32; start[count] as usize];
            for (v, &c) in of.iter().enumerate() {
                if c != u32::MAX {
                    list[fill[c as usize] as usize] = v as u32;
                    fill[c as usize] += 1;
                }
            }
            (start, list)
        };
        let (ustart, umembers) = csr(&ucomp);
        let (hstart, hmembers) = csr(&hcomp);
        // A hub alone is the hub of a rule that spans components.
        self.stats.settled_rules +=
            (0..mc).filter(|&j| !sat[j] && hcomp[j] == u32::MAX).count() as u64;

        let mut items = Vec::new();
        let mut emit: Vec<u32> = head;
        for c in (0..count).rev() {
            let ups: Vec<u32> = umembers[ustart[c] as usize..ustart[c + 1] as usize]
                .iter()
                .map(|&i| updates[i as usize])
                .collect();
            let hubs = &hmembers[hstart[c] as usize..hstart[c + 1] as usize];
            let internal: Vec<u32> = hubs
                .iter()
                .filter(|&&j| !external[j as usize])
                .map(|&j| clauses[j as usize])
                .collect();
            // The other hubs of this component belong to rules that span components.
            self.stats.settled_rules += (hubs.len() - internal.len()) as u64;
            if internal.is_empty() {
                emit.extend_from_slice(&ups);
                continue;
            }
            if !emit.is_empty() {
                items.push(Item::Emit(std::mem::take(&mut emit)));
            }
            if internal.len() == hubs.len() {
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
        if items.iter().any(|it| !matches!(it, Item::Emit(_))) {
            // The degrees of a component to solve or decompose again count only its clauses.
            for (j, &c) in clauses.iter().enumerate() {
                if !sat[j] && external[j] {
                    for &u in rules.neg(c) {
                        self.ndeg[u as usize] -= 1;
                    }
                    for &w in rules.pos(c) {
                        self.pdeg[w as usize] -= 1;
                    }
                }
            }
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
    /// Marks the peeled updates in `removed` and the clauses they satisfy in `sat` (every
    /// update of a clause left is left), and returns the updates to apply first (in order) and
    /// those to apply last (in order).
    fn peel(
        &mut self,
        updates: &[u32],
        clauses: &[u32],
        occ: &mut Occ,
        removed: &mut [bool],
        sat: &mut [bool],
    ) -> (Vec<u32>, Vec<u32>) {
        let rules = self.rules;
        let k = updates.len();
        let mc = clauses.len();
        // Per update: unsatisfied clauses that hold it in `P` (`pdeg`) and in `N` (`ndeg`).
        let mut queue: Vec<u32> = (0..k as u32)
            .filter(|&i| {
                let u = updates[i as usize] as usize;
                self.pdeg[u] == 0 || self.ndeg[u] == 0
            })
            .collect();
        let (mut head, mut tail) = (Vec::new(), Vec::new());
        // The first few peeled updates find their clauses by a scan of the clauses left, which
        // is cheaper than the occurrences of all updates: a bit test per clause with the masks,
        // else a look at the side (`P`; the occurrences in `N` are needed later anyway).
        let masks = !rules.masks.is_empty();
        let scan_limit = if masks { 8 } else { 2 };
        if !masks {
            occ.build(rules, &self.loc, updates, clauses, sat, &self.ndeg, true);
        }
        let mut scans = 0;
        let mut found: Vec<u32> = Vec::new();
        let mut q = 0;
        while q < queue.len() {
            let i = queue[q] as usize;
            q += 1;
            if removed[i] {
                continue;
            }
            removed[i] = true;
            let u = updates[i];
            // First if nothing unsatisfied needs it applied late; else last.
            let first = self.pdeg[u as usize] == 0;
            if first {
                head.push(u);
            } else {
                tail.push(u);
            }
            // The clauses that hold `u` in `N` (first) or `P` (last), ascending.
            let built = if first {
                !occ.nstart.is_empty()
            } else {
                !occ.pstart.is_empty()
            };
            let scan = !built && scans < scan_limit;
            if scan {
                scans += 1;
                found.clear();
                if masks {
                    let w = (u >> 6) as usize + if first { 0 } else { 2 };
                    let b = 1u64 << (u & 63);
                    found.extend(
                        (0..mc)
                            .filter(|&j| !sat[j] && rules.masks[clauses[j] as usize][w] & b != 0)
                            .map(|j| j as u32),
                    );
                } else {
                    debug_assert!(!first, "the occurrences in N are built");
                    found.extend(
                        (0..mc)
                            .filter(|&j| !sat[j] && rules.pos(clauses[j]).contains(&u))
                            .map(|j| j as u32),
                    );
                }
            } else if !built {
                let deg = if first { &self.ndeg } else { &self.pdeg };
                occ.build(rules, &self.loc, updates, clauses, sat, deg, first);
            }
            let list = if scan {
                &found[..]
            } else if first {
                occ.nocc(i)
            } else {
                occ.pocc(i)
            };
            for &j in list {
                let j = j as usize;
                if sat[j] {
                    continue;
                }
                sat[j] = true;
                for &x in rules.neg(clauses[j]) {
                    let x = x as usize;
                    self.ndeg[x] -= 1;
                    let v = self.loc[x] as usize;
                    if self.ndeg[x] == 0 && !removed[v] {
                        queue.push(v as u32);
                    }
                }
                for &x in rules.pos(clauses[j]) {
                    let x = x as usize;
                    self.pdeg[x] -= 1;
                    let v = self.loc[x] as usize;
                    if self.pdeg[x] == 0 && !removed[v] {
                        queue.push(v as u32);
                    }
                }
            }
        }
        tail.reverse();
        (head, tail)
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
        // Each clause's local updates, `N` then `P`, and the clauses of each update in `N` and
        // in `P` (ascending), whose numbers are the degrees of the component's updates.
        let mut nstart = vec![0u32; k + 1];
        let mut pstart = vec![0u32; k + 1];
        for (i, &u) in updates.iter().enumerate() {
            nstart[i + 1] = nstart[i] + self.ndeg[u as usize];
            pstart[i + 1] = pstart[i] + self.pdeg[u as usize];
        }
        let total = (nstart[k] + pstart[k]) as usize;
        let mut cstart = Vec::with_capacity(mc + 1);
        let mut nsplit = Vec::with_capacity(mc);
        let mut nocc = vec![0u32; nstart[k] as usize];
        let mut nf = nstart[..k].to_vec();
        let threads = par_threads(total, rules.threads);
        let local = if threads > 1 {
            // The places of the sides and the clauses of each update in `N` first, then the
            // sides themselves on several threads.
            let mut at = 0u32;
            for (j, &c) in clauses.iter().enumerate() {
                cstart.push(at);
                let ns = rules.neg(c);
                for &u in ns {
                    let lu = self.loc[u as usize] as usize;
                    nocc[nf[lu] as usize] = j as u32;
                    nf[lu] += 1;
                }
                nsplit.push(at + ns.len() as u32);
                at += rules.all(c).len() as u32;
            }
            cstart.push(at);
            let mut local = vec![0u32; total];
            let loc = &self.loc;
            par_fill(
                mc,
                threads,
                &mut local,
                |j| cstart[j] as usize,
                |js, mut rest| {
                    for &c in &clauses[js] {
                        let all = rules.all(c);
                        let (out, tail) = rest.split_at_mut(all.len());
                        rest = tail;
                        for (o, &u) in out.iter_mut().zip(all) {
                            *o = loc[u as usize];
                        }
                    }
                },
            );
            local
        } else {
            let mut local: Vec<u32> = Vec::with_capacity(total);
            for (j, &c) in clauses.iter().enumerate() {
                cstart.push(local.len() as u32);
                for &u in rules.neg(c) {
                    let lu = self.loc[u as usize];
                    local.push(lu);
                    nocc[nf[lu as usize] as usize] = j as u32;
                    nf[lu as usize] += 1;
                }
                nsplit.push(local.len() as u32);
                local.extend(rules.pos(c).iter().map(|&w| self.loc[w as usize]));
            }
            cstart.push(local.len() as u32);
            local
        };
        debug_assert_eq!(local.len(), total);
        debug_assert!((0..k).all(|i| nf[i] == nstart[i + 1]));
        // The lists of the clauses with each update in `P` are built only for the mirrored
        // direction of the learn search.
        let mut occ = GOcc {
            nstart,
            nocc,
            pstart,
            pocc: Vec::new(),
        };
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
            match self.learn(k, &cl, clauses, &mut occ) {
                Learnt::Order(order) => return Ok(global(order)),
                Learnt::Proof(given) => return Err((Outcome::Unsat, given)),
                Learnt::Budget(last) => {
                    self.stats.handoffs += 1;
                    Some(last)
                }
            }
        } else if self.tuning.guided {
            let (guess, valid) = greedy(k, &cstart, &nsplit, &local, &occ);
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
    fn learn(&mut self, k: usize, cl: &Local, clauses: &[u32], occ: &mut GOcc) -> Learnt {
        // The pairs that the greedy order satisfies the rules with start the watched pairs.
        let want_pairs = Watch::fits(k);
        match greedy_run::<false>(
            k,
            cl.cstart,
            cl.nsplit,
            cl.local,
            occ,
            usize::MAX,
            want_pairs,
        ) {
            Pass::Order(order) => {
                self.stats.initial_order_valid += 1;
                Learnt::Order(order)
            }
            Pass::Stuck(s) => self.learn_from(k, cl, clauses, s, occ),
        }
    }

    fn learn_from(
        &mut self,
        k: usize,
        cl: &Local,
        clauses: &[u32],
        stuck: Stuck,
        occ: &mut GOcc,
    ) -> Learnt {
        let mc = cl.nsplit.len();
        let lf = self.tuning.learnt_first;
        let mut dirs = vec![Dir::new(k, mc, false, &stuck, cl, lf, &mut self.spare)];
        let mut scratch = std::mem::take(&mut self.scratch);
        let r = self.learn_dirs(k, cl, clauses, occ, &mut dirs, &mut scratch);
        self.scratch = scratch;
        self.spare.extend(dirs.into_iter().map(|d| d.st));
        r
    }

    fn learn_dirs(
        &mut self,
        k: usize,
        cl: &Local,
        clauses: &[u32],
        occ: &mut GOcc,
        dirs: &mut Vec<Dir>,
        scratch: &mut Scratch,
    ) -> Learnt {
        let mc = cl.nsplit.len();
        let lf = self.tuning.learnt_first;
        let mut pos = vec![0u32; k];
        let mut at = vec![0u32; k];
        let mut dead_ends = 0u64;
        let mut turn = 0usize;
        let mirror_at = mirror_after(cl.local.len());
        loop {
            if dirs.len() == 1 && dead_ends >= mirror_at {
                // Start the mirrored direction from its own greedy order: one more candidate.
                self.stats.mirrored += 1;
                self.stats.candidates += 1;
                occ.build_pocc(k, cl);
                let pass =
                    greedy_run::<true>(k, cl.cstart, cl.nsplit, cl.local, occ, usize::MAX, false);
                match pass {
                    Pass::Order(mut order) => {
                        self.stats.learn_components += 1;
                        order.reverse();
                        return Learnt::Order(order);
                    }
                    Pass::Stuck(s) => {
                        let mut dir = Dir::new(k, mc, true, &s, cl, lf, &mut self.spare);
                        if let (Some(w), Some(fw)) = (dir.watch.as_mut(), dirs[0].watch.as_ref()) {
                            // The pairs that the forward direction's last checked order has in
                            // the right order keep their rules satisfied for this direction's
                            // orders too, as long as they stay in that order; the rules that
                            // the forward direction activated are not watched there.
                            w.seed(fw, &dirs[0].active);
                        }
                        dirs.push(dir)
                    }
                }
            }
            let d = turn % dirs.len();
            let last = dead_ends + 1 >= self.max_dead_ends;
            match self.step(k, cl, &mut dirs[d], scratch, &mut pos, &mut at, last) {
                Step::Order(order) => {
                    self.stats.learn_components += 1;
                    return Learnt::Order(order);
                }
                Step::Proof(proof) => {
                    self.stats.proof_rules += proof.len() as u64;
                    return Learnt::Proof(proof.iter().map(|&j| clauses[j as usize]).collect());
                }
                Step::Round => {}
                Step::Dead => {
                    dead_ends += 1;
                    if dead_ends >= self.max_dead_ends {
                        // The solver takes over from the forward direction's candidate: its
                        // applied prefix (the dead end, when that was its own), then the
                        // updates left in its reference order.
                        let fw = &dirs[0];
                        let mut last = fw.st.trail.clone();
                        let mut rest: Vec<u32> = (0..k as u32)
                            .filter(|&u| !fw.st.applied[u as usize])
                            .collect();
                        rest.sort_unstable_by_key(|&u| fw.refpos[u as usize]);
                        last.extend_from_slice(&rest);
                        return Learnt::Budget(last);
                    }
                }
            }
            turn += 1;
        }
    }

    /// One step of a direction of the learn search: apply updates until every update is applied
    /// or a dead end, and learn from it, unless it is the `last` dead end allowed (then the
    /// solver takes over from it and nothing is learnt).
    #[allow(clippy::too_many_arguments)]
    fn step(
        &mut self,
        k: usize,
        cl: &Local,
        dir: &mut Dir,
        scratch: &mut Scratch,
        pos: &mut [u32],
        at: &mut [u32],
        last: bool,
    ) -> Step {
        let st = &mut dir.st;
        while let Some(u) = st.pick(&dir.refpos, &dir.refat) {
            st.apply(u);
        }
        if st.trail.len() == k {
            // A full order: valid for the active rules; check the others (forward positions).
            for (i, &u) in st.trail.iter().enumerate() {
                let p = if dir.rev { k - 1 - i } else { i };
                pos[u as usize] = p as u32;
                at[p] = u;
            }
            let mut broken = match dir.watch.as_mut() {
                Some(w) => w.broken(cl, &dir.active, pos, at),
                None => broken_rules(cl, &dir.active, pos),
            };
            if broken.len() > BATCH {
                // The `BATCH` rules with the fewest pairs (then the smallest index) are
                // activated; the others are checked again with the next order.
                broken.select_nth_unstable_by_key(BATCH, |&j| (cl.pairs(j as usize), j));
                if let Some(w) = dir.watch.as_mut() {
                    w.fresh.extend_from_slice(&broken[BATCH..]);
                }
                broken.truncate(BATCH);
                broken.sort_unstable();
            }
            if broken.is_empty() {
                let mut order = st.trail.clone();
                if dir.rev {
                    order.reverse();
                }
                return Step::Order(order);
            }
            self.stats.learn_rounds += 1;
            self.stats.candidates += 1;
            self.stats.activated_rules += broken.len() as u64;
            let first = st.rule.len();
            for &j in &broken {
                dir.active[j as usize] = true;
                let (n, p) = if dir.rev {
                    (cl.pos(j as usize), cl.neg(j as usize))
                } else {
                    (cl.neg(j as usize), cl.pos(j as usize))
                };
                st.add(n, p, j, &[]);
            }
            for (i, &u) in st.trail.iter().enumerate() {
                dir.refpos[u as usize] = i as u32;
                dir.refat[i] = u;
            }
            st.lo = 0;
            st.repair(first, false);
            return Step::Round;
        }
        self.stats.dead_ends += 1;
        dir.dead_ends += 1;
        let (nk, _) = st.knots_earliest(scratch);
        if let Some(i) = (0..nk).find(|&i| scratch.knot_b(i).is_empty()) {
            return Step::Proof(st.unwind(scratch.knot_why(i)));
        }
        if last {
            return Step::Dead;
        }
        let first = st.rule.len();
        for i in 0..nk {
            let (a, b) = (scratch.knot_a(i), scratch.knot_b(i));
            self.stats.learnt_rules += 1;
            self.stats.learnt_a_updates += a.len() as u64;
            self.stats.learnt_b_updates += b.len() as u64;
            st.add(a, b, LEARNT, scratch.knot_why(i));
        }
        st.repair(first, true);
        self.stats.candidates += 1;
        Step::Dead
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
        self.round_inner(k, cl, chosen, cand)
    }

    fn round_inner(
        &mut self,
        k: usize,
        cl: &Local,
        chosen: &[u32],
        cand: Option<&[u32]>,
    ) -> Result<Vec<u32>, Outcome> {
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

/// The `rule` of an active rule that was learnt (see [`Active::add`]).
const LEARNT: u32 = u32::MAX;

/// The active rules of the learn search on one component, with the applied prefix `trail` and,
/// per rule, counters that `apply` and `undo` keep exact: rule `r` blocks update `w` iff none
/// of its `N` is applied (`napp == 0`) and `w` is its only unapplied `P` update (`punapp == 1`,
/// `pxor == w`, the XOR of its unapplied `P` updates). `blocking[w]` counts those rules, and
/// `lnu[u]` the unsatisfied learnt rules with `u` in `N`.
struct Active {
    k: usize,
    learnt_first: bool,
    /// Rule `r` has its `N` in `lits[start[r]..split[r]]` and its `P` in
    /// `lits[split[r]..start[r + 1]]`.
    start: Vec<u32>,
    split: Vec<u32>,
    lits: Vec<u32>,
    /// The component's rule (local index), or `LEARNT`.
    rule: Vec<u32>,
    /// Tie-break of blockers: the rule's index, learnt rules after all rules of the component
    /// in the order learnt.
    rank: Vec<u32>,
    /// A learnt rule's premises (active rules) are `prem[pstart[r]..pstart[r + 1]]`.
    pstart: Vec<u32>,
    prem: Vec<u32>,
    napp: Vec<u32>,
    punapp: Vec<u32>,
    pxor: Vec<u32>,
    /// Active rules with the update in `N`, and in `P`.
    nocc: Vec<Vec<u32>>,
    pocc: Vec<Vec<u32>>,
    applied: Vec<bool>,
    /// Position in `trail` of each applied update.
    tpos: Vec<u32>,
    trail: Vec<u32>,
    blocking: Vec<u32>,
    lnu: Vec<u32>,
    learnt: u32,
    /// The updates whose `lnu` turned positive, each once (`inhot`); some may be back at 0.
    hot: Vec<u32>,
    inhot: Vec<bool>,
    /// Every reference position below `lo` holds an applied update (see [`Active::pick`]).
    lo: usize,
}

impl Active {
    fn new(k: usize, learnt_first: bool) -> Self {
        Active {
            k,
            learnt_first,
            start: vec![0],
            split: Vec::new(),
            lits: Vec::new(),
            rule: Vec::new(),
            rank: Vec::new(),
            pstart: vec![0],
            prem: Vec::new(),
            napp: Vec::new(),
            punapp: Vec::new(),
            pxor: Vec::new(),
            nocc: vec![Vec::new(); k],
            pocc: vec![Vec::new(); k],
            applied: vec![false; k],
            tpos: vec![u32::MAX; k],
            trail: Vec::with_capacity(k),
            blocking: vec![0; k],
            lnu: vec![0; k],
            learnt: 0,
            hot: Vec::new(),
            inhot: vec![false; k],
            lo: 0,
        }
    }

    /// Like [`Active::new`], keeping the allocations.
    fn reset(&mut self, k: usize, learnt_first: bool) {
        self.k = k;
        self.learnt_first = learnt_first;
        self.start.clear();
        self.start.push(0);
        self.split.clear();
        self.lits.clear();
        self.rule.clear();
        self.rank.clear();
        self.pstart.clear();
        self.pstart.push(0);
        self.prem.clear();
        self.napp.clear();
        self.punapp.clear();
        self.pxor.clear();
        for l in self.nocc.iter_mut().chain(self.pocc.iter_mut()) {
            l.clear();
        }
        self.nocc.resize_with(k, Vec::new);
        self.pocc.resize_with(k, Vec::new);
        self.applied.clear();
        self.applied.resize(k, false);
        self.tpos.clear();
        self.tpos.resize(k, u32::MAX);
        self.trail.clear();
        self.blocking.clear();
        self.blocking.resize(k, 0);
        self.lnu.clear();
        self.lnu.resize(k, 0);
        self.learnt = 0;
        self.hot.clear();
        self.inhot.clear();
        self.inhot.resize(k, false);
        self.lo = 0;
    }

    fn neg(&self, r: usize) -> &[u32] {
        &self.lits[self.start[r] as usize..self.split[r] as usize]
    }

    fn pos(&self, r: usize) -> &[u32] {
        &self.lits[self.split[r] as usize..self.start[r + 1] as usize]
    }

    /// Activates the rule `N`, `P` (the component's rule `rule`, or `LEARNT` from the active
    /// rules `premises`), with counters for the applied prefix.
    fn add(&mut self, n: &[u32], p: &[u32], rule: u32, premises: &[u32]) {
        let r = self.rule.len() as u32;
        self.lits.extend_from_slice(n);
        self.split.push(self.lits.len() as u32);
        self.lits.extend_from_slice(p);
        self.start.push(self.lits.len() as u32);
        self.rule.push(rule);
        self.rank.push(if rule == LEARNT {
            self.learnt += 1;
            u32::MAX / 2 + self.learnt
        } else {
            rule
        });
        self.prem.extend_from_slice(premises);
        self.pstart.push(self.prem.len() as u32);
        let na = n.iter().filter(|&&u| self.applied[u as usize]).count() as u32;
        let (mut pu, mut px) = (0u32, 0u32);
        for &w in p {
            if !self.applied[w as usize] {
                pu += 1;
                px ^= w;
            }
        }
        self.napp.push(na);
        self.punapp.push(pu);
        self.pxor.push(px);
        for &u in n {
            self.nocc[u as usize].push(r);
        }
        for &w in p {
            self.pocc[w as usize].push(r);
        }
        if na == 0 {
            if pu == 1 {
                self.blocking[px as usize] += 1;
            }
            if rule == LEARNT {
                for &u in n {
                    self.lnu[u as usize] += 1;
                    if !self.inhot[u as usize] {
                        self.inhot[u as usize] = true;
                        self.hot.push(u);
                    }
                }
            }
        }
    }

    fn apply(&mut self, u: u32) {
        let ui = u as usize;
        debug_assert!(
            !self.applied[ui] && self.blocking[ui] == 0,
            "apply a blocked update"
        );
        self.applied[ui] = true;
        self.tpos[ui] = self.trail.len() as u32;
        self.trail.push(u);
        for &r in &self.nocc[ui] {
            let r = r as usize;
            if self.napp[r] == 0 {
                if self.punapp[r] == 1 {
                    self.blocking[self.pxor[r] as usize] -= 1;
                }
                if self.rule[r] == LEARNT {
                    let (a, b) = (self.start[r] as usize, self.split[r] as usize);
                    for &x in &self.lits[a..b] {
                        self.lnu[x as usize] -= 1;
                    }
                }
            }
            self.napp[r] += 1;
        }
        for &r in &self.pocc[ui] {
            let r = r as usize;
            self.punapp[r] -= 1;
            self.pxor[r] ^= u;
            if self.napp[r] == 0 && self.punapp[r] == 1 {
                self.blocking[self.pxor[r] as usize] += 1;
            }
        }
    }

    /// Undoes the last applied update.
    fn undo(&mut self) {
        let u = self.trail.pop().expect("an applied update");
        let ui = u as usize;
        self.applied[ui] = false;
        self.lo = 0;
        for &r in &self.pocc[ui] {
            let r = r as usize;
            if self.napp[r] == 0 && self.punapp[r] == 1 {
                self.blocking[self.pxor[r] as usize] -= 1;
            }
            self.punapp[r] += 1;
            self.pxor[r] ^= u;
            if self.napp[r] == 0 && self.punapp[r] == 1 {
                self.blocking[self.pxor[r] as usize] += 1;
            }
        }
        for &r in &self.nocc[ui] {
            let r = r as usize;
            self.napp[r] -= 1;
            if self.napp[r] == 0 {
                if self.punapp[r] == 1 {
                    self.blocking[self.pxor[r] as usize] += 1;
                }
                if self.rule[r] == LEARNT {
                    let (a, b) = (self.start[r] as usize, self.split[r] as usize);
                    for &x in &self.lits[a..b] {
                        self.lnu[x as usize] += 1;
                        if !self.inhot[x as usize] {
                            self.inhot[x as usize] = true;
                            self.hot.push(x);
                        }
                    }
                }
            }
        }
    }

    /// Undoes the applied updates back to the first `len`.
    fn backjump(&mut self, len: usize) {
        while self.trail.len() > len {
            self.undo();
        }
    }

    /// The next update: unapplied and not blocked; with `learnt_first` in the most unsatisfied
    /// learnt rules' `N`, then the earliest in `refpos`. `at` is the inverse of `refpos`.
    ///
    /// The updates with unsatisfied learnt rules are all in `hot` (applied ones have none), so
    /// only they can beat the earliest available update in `refpos`, which the scan from `lo`
    /// finds.
    fn pick(&mut self, refpos: &[u32], at: &[u32]) -> Option<u32> {
        if self.learnt_first {
            let mut best: Option<(u32, Reverse<u32>)> = None;
            let mut arg = None;
            let mut i = 0;
            while i < self.hot.len() {
                let u = self.hot[i] as usize;
                if self.lnu[u] == 0 {
                    self.inhot[u] = false;
                    self.hot.swap_remove(i);
                    continue;
                }
                i += 1;
                if self.applied[u] || self.blocking[u] != 0 {
                    continue;
                }
                let key = (self.lnu[u], Reverse(refpos[u]));
                if best.is_none_or(|b| key > b) {
                    best = Some(key);
                    arg = Some(u as u32);
                }
            }
            if arg.is_some() {
                return arg;
            }
        }
        while self.lo < self.k && self.applied[at[self.lo] as usize] {
            self.lo += 1;
        }
        at[self.lo..]
            .iter()
            .copied()
            .find(|&u| !self.applied[u as usize] && self.blocking[u as usize] == 0)
    }

    /// The knots of the earliest doomed prefix at a dead end, and its length `t`. A blocker `c`
    /// of an unapplied update `u` at the dead end blocks it in every prefix of length at least
    /// `from(c)` (one past its other `P` updates' latest position; its `N` is unapplied
    /// throughout). A prefix of length `t` is doomed when the unapplied updates have a nonempty
    /// subset `K` in which every update has a blocker with `from <= t` and `N` inside `K`: no
    /// update of `K` can ever be applied. Doom grows with `t` and the dead end itself is doomed;
    /// one sweep down from it finds the shortest doomed prefix. Its knots (sink components of
    /// the waiting graph on the greatest such `K`) all have their latest `B` update at `t - 1`
    /// (an earlier one would be a shorter doomed prefix), and `t == 0` is a knot with an empty
    /// `B`.
    fn knots_earliest(&self, s: &mut Scratch) -> (usize, usize) {
        let k = self.k;
        // Blocker entries of each unapplied update (CSR over all updates): rule, `from`, owner.
        // The update's `blocking` count says how many to look for, latest rules first (learnt
        // rules come last and block most).
        s.bstart.clear();
        s.bstart.resize(k + 1, 0);
        s.bl.clear();
        s.owner.clear();
        for u in 0..k {
            if !self.applied[u] {
                let mut need = self.blocking[u];
                for &c in self.pocc[u].iter().rev() {
                    if need == 0 {
                        break;
                    }
                    let ci = c as usize;
                    if self.napp[ci] == 0 && self.punapp[ci] == 1 {
                        need -= 1;
                        let from = self
                            .pos(ci)
                            .iter()
                            .filter(|&&w| w as usize != u)
                            .map(|&w| self.tpos[w as usize] + 1)
                            .max()
                            .unwrap_or(0);
                        s.bl.push((c, from));
                        s.owner.push(u as u32);
                    }
                }
            }
            s.bstart[u + 1] = s.bl.len() as u32;
        }
        // Entries by the updates of their `N` (CSR over all updates; all of them unapplied).
        s.nstart.clear();
        s.nstart.resize(k + 1, 0);
        for &(c, _) in &s.bl {
            for &x in self.neg(c as usize) {
                s.nstart[x as usize + 1] += 1;
            }
        }
        for x in 0..k {
            s.nstart[x + 1] += s.nstart[x];
        }
        s.nent.clear();
        s.nent.resize(s.nstart[k] as usize, 0);
        s.fill.clear();
        s.fill.extend_from_slice(&s.nstart[..k]);
        for (e, &(c, _)) in s.bl.iter().enumerate() {
            for &x in self.neg(c as usize) {
                let x = x as usize;
                s.nent[s.fill[x] as usize] = e as u32;
                s.fill[x] += 1;
            }
        }
        // The prefix of length `t` dooms the greatest set `K` of unapplied updates each with an
        // entry that counts: `from <= t` and no update of its `N` escapes (is outside `K`). It
        // is found from below: an update with no counting entry escapes, and so its entries'
        // owners lose those entries. As `t` falls, entries stop counting and escapes only grow,
        // so one sweep down from the dead end (where every unapplied update is doomed) finds
        // the least doomed length: the last one before every update has escaped (or 0).
        // `esc[u]`: the length at which update `u` escaped (`NIL`: never; `APPLIED`: applied).
        let hi = self.trail.len();
        let r = k - hi;
        s.fstart.clear();
        s.fstart.resize(hi + 2, 0);
        for &(_, from) in &s.bl {
            s.fstart[from as usize + 1] += 1;
        }
        for f in 0..=hi {
            s.fstart[f + 1] += s.fstart[f];
        }
        s.fent.clear();
        s.fent.resize(s.bl.len(), 0);
        s.fill.clear();
        s.fill.extend_from_slice(&s.fstart[..=hi]);
        for (e, &(_, from)) in s.bl.iter().enumerate() {
            let f = from as usize;
            s.fent[s.fill[f] as usize] = e as u32;
            s.fill[f] += 1;
        }
        s.usable.clear();
        s.usable.extend(s.bstart.windows(2).map(|w| w[1] - w[0]));
        s.esc.clear();
        s.esc
            .extend(self.applied.iter().map(|&a| if a { APPLIED } else { NIL }));
        debug_assert!(
            (0..k).all(|u| self.applied[u] || s.usable[u] > 0),
            "the dead end blocks every update"
        );
        // 1 while the entry counts.
        s.out.clear();
        s.out.resize(s.bl.len(), 1);
        s.queue.clear();
        let mut escaped = 0;
        // Entry `e` stops counting at length `t`; escapes follow.
        let drop_entry = |s: &mut Scratch, e: usize, t: u32, escaped: &mut usize| {
            if s.out[e] == 0 {
                return;
            }
            s.out[e] = 0;
            let o = s.owner[e] as usize;
            s.usable[o] -= 1;
            if s.usable[o] == 0 && s.esc[o] == NIL {
                s.esc[o] = t;
                *escaped += 1;
                s.queue.push(o as u32);
            }
        };
        let mut t = hi as u32;
        let mut cut = NIL;
        while t > 0 {
            let l = t - 1;
            for q in s.fstart[t as usize]..s.fstart[t as usize + 1] {
                drop_entry(s, s.fent[q as usize] as usize, l, &mut escaped);
            }
            while let Some(x) = s.queue.pop() {
                for q in s.nstart[x as usize]..s.nstart[x as usize + 1] {
                    drop_entry(s, s.nent[q as usize] as usize, l, &mut escaped);
                }
            }
            if escaped == r {
                cut = l;
                break;
            }
            t = l;
        }
        // `K` at `t`: the updates that escaped only at `t - 1`, or never (`esc == cut`), in
        // ascending order; one blocker each: usable at `t`, `N` inside K; fewest `P`, fewest
        // `N`, rank.
        s.members.clear();
        s.local.clear();
        s.local.resize(k, u32::MAX);
        for u in 0..k {
            if s.esc[u] == cut {
                s.local[u] = s.members.len() as u32;
                s.members.push(u as u32);
            }
        }
        debug_assert!(
            !s.members.is_empty(),
            "the least doomed length dooms some update"
        );
        s.blocker.clear();
        for &u in &s.members {
            let u = u as usize;
            let c = s.bl[s.bstart[u] as usize..s.bstart[u + 1] as usize]
                .iter()
                .filter(|&&(c, from)| {
                    from <= t
                        && self
                            .neg(c as usize)
                            .iter()
                            .all(|&x| s.esc[x as usize] == cut)
                })
                .map(|&(c, _)| c)
                .min_by_key(|&c| {
                    let c = c as usize;
                    (self.pos(c).len(), self.neg(c).len(), self.rank[c])
                })
                .expect("a doomed update has a blocker inside");
            s.blocker.push(c);
        }
        let kr = s.members.len();
        s.offsets.clear();
        s.offsets.push(0);
        s.targets.clear();
        for &c in &s.blocker {
            for &a in self.neg(c as usize) {
                s.targets.push(s.local[a as usize]);
            }
            s.offsets.push(s.targets.len() as u32);
        }
        let count = tarjan(kr, &s.offsets, &s.targets, &mut s.tj);
        let comp = &s.tj.comp;
        s.sink.clear();
        s.sink.resize(count as usize, true);
        for li in 0..kr {
            for &x in &s.targets[s.offsets[li] as usize..s.offsets[li + 1] as usize] {
                if comp[li] != comp[x as usize] {
                    s.sink[comp[li] as usize] = false;
                }
            }
        }
        // Members of each sink component in ascending order of `li` (counting sort).
        s.mark.clear();
        s.mark.resize(k, u32::MAX);
        s.kstart.clear();
        s.ka.clear();
        s.kb.clear();
        s.kw.clear();
        s.cstart.clear();
        s.cstart.resize(count as usize + 1, 0);
        for &c in &comp[..kr] {
            s.cstart[c as usize + 1] += 1;
        }
        for c in 0..count as usize {
            s.cstart[c + 1] += s.cstart[c];
        }
        s.cfill.clear();
        s.cfill.extend_from_slice(&s.cstart[..count as usize]);
        s.cmem.clear();
        s.cmem.resize(kr, 0);
        for (li, &c) in comp[..kr].iter().enumerate() {
            let c = c as usize;
            s.cmem[s.cfill[c] as usize] = li as u32;
            s.cfill[c] += 1;
        }
        for c in 0..count {
            if !s.sink[c as usize] {
                continue;
            }
            s.kstart
                .push([s.ka.len() as u32, s.kb.len() as u32, s.kw.len() as u32]);
            let b0 = s.kb.len();
            for q in s.cstart[c as usize]..s.cstart[c as usize + 1] {
                let li = s.cmem[q as usize] as usize;
                let u = s.members[li];
                s.ka.push(u);
                s.kw.push(s.blocker[li]);
                for &w in self.pos(s.blocker[li] as usize) {
                    if w != u && s.mark[w as usize] != c {
                        s.mark[w as usize] = c;
                        s.kb.push(w);
                    }
                }
            }
            s.kb[b0..].sort_unstable();
        }
        let nk = s.kstart.len();
        s.kstart
            .push([s.ka.len() as u32, s.kb.len() as u32, s.kw.len() as u32]);
        (nk, t as usize)
    }

    /// Undoes back to where the first of the rules added from `first` on is broken by the
    /// applied prefix (all of its `P` applied before any of its `N`): with `asserting`, back to
    /// just after its second latest `P` update, where it blocks the latest; else to before its
    /// latest.
    fn repair(&mut self, first: usize, asserting: bool) {
        let mut back = usize::MAX;
        for r in first..self.rule.len() {
            if self.punapp[r] != 0 || self.start[r] == self.start[r + 1] {
                continue;
            }
            let (mut l1, mut l2) = (None::<u32>, None::<u32>);
            for &w in self.pos(r) {
                let t = self.tpos[w as usize];
                if l1.is_none_or(|x| t > x) {
                    l2 = l1;
                    l1 = Some(t);
                } else if l2.is_none_or(|x| t > x) {
                    l2 = Some(t);
                }
            }
            let l1v = l1.expect("P is not empty");
            if self
                .neg(r)
                .iter()
                .any(|&u| self.applied[u as usize] && self.tpos[u as usize] < l1v)
            {
                continue;
            }
            let to = if asserting {
                l2.map_or(0, |x| x as usize + 1)
            } else {
                l1.expect("P is not empty") as usize
            };
            back = back.min(to);
        }
        if back != usize::MAX {
            self.backjump(back);
        }
    }

    /// The component's rules behind the active rules `why`: learnt rules replaced by their
    /// premises, ascending.
    fn unwind(&self, why: &[u32]) -> Vec<u32> {
        let mut seen = vec![false; self.rule.len()];
        let mut stack: Vec<u32> = why.to_vec();
        let mut proof = Vec::new();
        while let Some(r) = stack.pop() {
            let r = r as usize;
            if std::mem::replace(&mut seen[r], true) {
                continue;
            }
            if self.rule[r] == LEARNT {
                stack.extend_from_slice(
                    &self.prem[self.pstart[r] as usize..self.pstart[r + 1] as usize],
                );
            } else {
                proof.push(self.rule[r]);
            }
        }
        proof.sort_unstable();
        proof
    }
}

/// Broken rules activated per full order of the learn search: those with the fewest pairs.
const BATCH: usize = 8;

/// Dead ends of the forward direction of the learn search before the mirrored one starts, at
/// least.
const MIRROR_AFTER: u64 = 64;

/// Literals of a component's rules per dead end before the mirrored direction starts.
const MIRROR_LITERALS: usize = 4096;

/// Dead ends of the forward direction before the mirrored one starts, for a component whose
/// rules have `literals` literals. The mirrored direction starts with a greedy pass over all of
/// them and then takes every other turn, so it pays off only where the forward direction is
/// lost: it starts after [`MIRROR_AFTER`] dead ends, and on a large component, where that pass
/// costs more, after one per [`MIRROR_LITERALS`] literals.
fn mirror_after(literals: usize) -> u64 {
    MIRROR_AFTER.max((literals / MIRROR_LITERALS) as u64)
}

/// What one step of a direction of the learn search ended with.
enum Step {
    /// A full order that breaks rules, which are now active.
    Round,
    /// A dead end, learnt from.
    Dead,
    /// A valid order (forward).
    Order(Vec<u32>),
    /// No order: the component's rules behind it.
    Proof(Vec<u32>),
}

/// One direction of the learn search on a component: forward, or (`rev`) on the mirrored rules,
/// which orders the updates from the last one.
struct Dir {
    rev: bool,
    st: Active,
    /// Position of each update in the order the direction follows (its own direction), and
    /// the update at each position.
    refpos: Vec<u32>,
    refat: Vec<u32>,
    /// The component's rules that are active.
    active: Vec<bool>,
    watch: Option<Watch>,
    dead_ends: u64,
}

impl Dir {
    /// A direction that goes on from where its greedy order got stuck.
    fn new(
        k: usize,
        mc: usize,
        rev: bool,
        stuck: &Stuck,
        cl: &Local,
        learnt_first: bool,
        spare: &mut Vec<Active>,
    ) -> Dir {
        let st = match spare.pop() {
            Some(mut st) => {
                st.reset(k, learnt_first);
                st
            }
            None => Active::new(k, learnt_first),
        };
        let mut dir = Dir {
            rev,
            st,
            refpos: vec![0u32; k],
            refat: vec![0u32; k],
            active: vec![false; mc],
            watch: Watch::new(k, mc),
            dead_ends: 0,
        };
        if let (Some(w), false) = (dir.watch.as_mut(), stuck.pairs.is_empty()) {
            w.plant(&stuck.pairs);
        }
        for (i, &u) in stuck.prefix.iter().chain(&stuck.rest).enumerate() {
            dir.refpos[u as usize] = i as u32;
            dir.refat[i] = u;
        }
        dir.st.lo = 0;
        for &u in &stuck.prefix {
            dir.st.apply(u);
        }
        for &j in &stuck.blocker {
            if !std::mem::replace(&mut dir.active[j as usize], true) {
                let (n, p) = dir.sides(cl, j as usize);
                dir.st.add(n, p, j, &[]);
            }
        }
        dir
    }

    /// The `N` and `P` sides of the component's rule `j` in this direction.
    fn sides<'c>(&self, cl: &'c Local, j: usize) -> (&'c [u32], &'c [u32]) {
        if self.rev {
            (cl.pos(j), cl.neg(j))
        } else {
            (cl.neg(j), cl.pos(j))
        }
    }
}

/// Buffers of [`Active::knots_earliest`].
#[derive(Default)]
struct Scratch {
    bstart: Vec<u32>,
    bl: Vec<(u32, u32)>,
    owner: Vec<u32>,
    nstart: Vec<u32>,
    nent: Vec<u32>,
    fill: Vec<u32>,
    usable: Vec<u32>,
    out: Vec<u32>,
    queue: Vec<u32>,
    fstart: Vec<u32>,
    fent: Vec<u32>,
    esc: Vec<u32>,
    members: Vec<u32>,
    local: Vec<u32>,
    blocker: Vec<u32>,
    offsets: Vec<u32>,
    targets: Vec<u32>,
    tj: TarjanBuf,
    sink: Vec<bool>,
    mark: Vec<u32>,
    cstart: Vec<u32>,
    cfill: Vec<u32>,
    cmem: Vec<u32>,
    /// The knots of the last [`Active::knots_earliest`]: knot `i` has its updates `a` in
    /// `ka[kstart[i][0]..kstart[i + 1][0]]` (ascending), its `b` in `kb` (ascending), and its
    /// blockers (one per update of `a`) in `kw`, likewise.
    kstart: Vec<[u32; 3]>,
    ka: Vec<u32>,
    kb: Vec<u32>,
    kw: Vec<u32>,
}

impl Scratch {
    fn knot_a(&self, i: usize) -> &[u32] {
        &self.ka[self.kstart[i][0] as usize..self.kstart[i + 1][0] as usize]
    }

    fn knot_b(&self, i: usize) -> &[u32] {
        &self.kb[self.kstart[i][1] as usize..self.kstart[i + 1][1] as usize]
    }

    fn knot_why(&self, i: usize) -> &[u32] {
        &self.kw[self.kstart[i][2] as usize..self.kstart[i + 1][2] as usize]
    }
}

/// End of a bucket list of [`Watch`].
const NIL: u32 = u32::MAX;

/// An applied update in [`Active::knots_earliest`].
const APPLIED: u32 = u32::MAX - 1;

/// The inactive rules of a component, each watched by a pair `(a, b)` (`a` in `N`, `b` in `P`)
/// that the last checked order has in the right order (`a` before `b`): every order that keeps
/// the pair satisfies the rule. A new order needs a look only at the rules of the pairs that it
/// inverts.
struct Watch {
    k: usize,
    /// Bucket `a * k + b`: the first rule watched by `(a, b)`, `NIL` for none; `next` links the
    /// others.
    head: Vec<u32>,
    next: Vec<u32>,
    /// Buckets that may hold a rule, each once (`listed`).
    buckets: Vec<u32>,
    listed: Vec<bool>,
    /// Rules not watched yet: all of them, until the first check.
    fresh: Vec<u32>,
}

impl Watch {
    /// Whether a component of `k` updates has a bucket per pair.
    fn fits(k: usize) -> bool {
        k.checked_mul(k).is_some_and(|nb| nb <= 1 << 22)
    }

    /// `None` when the component has too many updates for a bucket per pair.
    fn new(k: usize, mc: usize) -> Option<Watch> {
        if !Watch::fits(k) {
            return None;
        }
        let nb = k * k;
        Some(Watch {
            k,
            head: vec![NIL; nb],
            next: vec![NIL; mc],
            buckets: Vec::new(),
            listed: vec![false; nb],
            fresh: (0..mc as u32).collect(),
        })
    }

    /// Watches each rule by the pair that the greedy order satisfied it with (`pairs`, from
    /// [`greedy_run`]); a rule without one (`NIL`) stays not watched yet. The rules that a
    /// direction starts with as active, the blockers, have none: an active rule is never
    /// watched (see [`Watch::seed`]).
    fn plant(&mut self, pairs: &[u32]) {
        self.fresh.clear();
        for (j, &b) in pairs.iter().enumerate() {
            if b == NIL {
                self.fresh.push(j as u32);
                continue;
            }
            let bi = b as usize;
            self.next[j] = self.head[bi];
            self.head[bi] = j as u32;
            if !self.listed[bi] {
                self.listed[bi] = true;
                self.buckets.push(b);
            }
        }
    }

    /// Takes the watched pairs of `other`, whose rules active in `other` (`other_active`) are
    /// not watched: they and the rules not watched yet in `other` are not watched yet here, each
    /// once (a rule active in `other` is not watched there, but can still be listed as not
    /// watched yet before `other`'s first check).
    fn seed(&mut self, other: &Watch, other_active: &[bool]) {
        self.head.clone_from(&other.head);
        self.next.clone_from(&other.next);
        self.buckets.clone_from(&other.buckets);
        self.listed.clone_from(&other.listed);
        self.fresh.clone_from(&other.fresh);
        let mut fresh = vec![false; other_active.len()];
        for &j in &self.fresh {
            fresh[j as usize] = true;
        }
        self.fresh.extend(
            (0..other_active.len() as u32)
                .filter(|&j| other_active[j as usize] && !fresh[j as usize]),
        );
    }

    /// The inactive rules that the order with positions `pos` breaks (`min pos(N) > max
    /// pos(P)`), ascending. They are no longer watched; every other inactive rule is, by a pair
    /// that `pos` keeps. `at` is the inverse of `pos`: the update at each position.
    fn broken(&mut self, cl: &Local, active: &[bool], pos: &[u32], at: &[u32]) -> Vec<u32> {
        let k = self.k;
        let mut todo = std::mem::take(&mut self.fresh);
        let buckets = std::mem::take(&mut self.buckets);
        let mut keep = Vec::with_capacity(buckets.len());
        for b in buckets {
            let bi = b as usize;
            if self.head[bi] == NIL {
                self.listed[bi] = false;
                continue;
            }
            if pos[bi / k] < pos[bi % k] {
                keep.push(b);
                continue;
            }
            self.listed[bi] = false;
            let mut r = std::mem::replace(&mut self.head[bi], NIL);
            while r != NIL {
                todo.push(r);
                r = self.next[r as usize];
            }
        }
        self.buckets = keep;
        let mut broken = Vec::new();
        for r in todo {
            let j = r as usize;
            if active[j] {
                continue;
            }
            // The earliest `N` and the latest `P` position, without branches.
            let mut first = u32::MAX;
            for &u in cl.neg(j) {
                first = first.min(pos[u as usize]);
            }
            let mut last = 0;
            for &w in cl.pos(j) {
                last = last.max(pos[w as usize]);
            }
            if first < last {
                let bi = at[first as usize] as usize * k + at[last as usize] as usize;
                self.next[j] = self.head[bi];
                self.head[bi] = r;
                if !self.listed[bi] {
                    self.listed[bi] = true;
                    self.buckets.push(bi as u32);
                }
            } else {
                broken.push(r);
            }
        }
        broken.sort_unstable();
        broken
    }
}

/// The rules of a component that are not active and that the order with positions `pos`
/// breaks (`min pos(N) > max pos(P)`), ascending.
fn broken_rules(cl: &Local, active: &[bool], pos: &[u32]) -> Vec<u32> {
    let mut out = Vec::new();
    for (j, &on) in active.iter().enumerate() {
        if on {
            continue;
        }
        let first = cl
            .neg(j)
            .iter()
            .map(|&u| pos[u as usize])
            .min()
            .expect("N is not empty");
        if !cl.pos(j).iter().any(|&w| pos[w as usize] > first) {
            out.push(j as u32);
        }
    }
    out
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
/// [`greedy_run`]). Returns the order and whether it is valid (the greedy never got stuck);
/// when stuck, the updates left follow the stuck prefix in ascending id.
fn greedy(
    k: usize,
    var_start: &[u32],
    nsplit: &[u32],
    local: &[u32],
    occ: &GOcc,
) -> (Vec<u32>, bool) {
    match greedy_run::<false>(k, var_start, nsplit, local, occ, usize::MAX, false) {
        Pass::Order(order) => (order, true),
        Pass::Stuck(s) => {
            let mut order = s.prefix;
            order.extend_from_slice(&s.rest);
            (order, false)
        }
    }
}

/// Where [`greedy_run`] got stuck.
struct Stuck {
    /// The updates applied, in order.
    prefix: Vec<u32>,
    /// The updates left, ascending; each is blocked.
    rest: Vec<u32>,
    /// For each of `rest`, a clause that blocks it: it is the clause's last unapplied `P`
    /// update and no `N` update is applied. The one with the fewest `P` updates, then the fewest
    /// `N` updates, then the lowest index (small `P` sides make small learnt rules).
    blocker: Vec<u32>,
    /// When asked for: per clause, the pair it was satisfied with, as a bucket of [`Watch`]
    /// (`NIL` for none); empty otherwise.
    pairs: Vec<u32>,
}

/// The outcome of [`greedy_run`].
enum Pass {
    /// A valid order.
    Order(Vec<u32>),
    /// Every update left is blocked.
    Stuck(Stuck),
}

/// Components of at most this many updates pick the next update of the greedy order by a scan;
/// larger ones use heaps (see [`greedy_run`]).
const LINEAR_PICK: usize = 256;

/// [`greedy_run`] forward, with the occurrences built.
#[cfg(test)]
fn greedy_pass(
    k: usize,
    var_start: &[u32],
    nsplit: &[u32],
    local: &[u32],
    learnt_from: usize,
) -> Pass {
    let occ = GOcc::build(k, var_start, nsplit, local);
    greedy_run::<false>(k, var_start, nsplit, local, &occ, learnt_from, false)
}

/// The clauses of a component that hold each update in `N` and in `P` (CSR over local update
/// ids; local clause indices, ascending). The lists of `P` (`pocc`) are empty until
/// [`GOcc::build_pocc`]: only the mirrored greedy pass reads them.
struct GOcc {
    nstart: Vec<u32>,
    nocc: Vec<u32>,
    pstart: Vec<u32>,
    pocc: Vec<u32>,
}

impl GOcc {
    /// Fills the lists of `P` (`pstart` already holds their offsets).
    fn build_pocc(&mut self, k: usize, cl: &Local) {
        if self.pocc.len() == self.pstart[k] as usize {
            return;
        }
        let mut pocc = vec![0u32; self.pstart[k] as usize];
        let mut pf = self.pstart[..k].to_vec();
        for j in 0..cl.nsplit.len() {
            for &w in cl.pos(j) {
                pocc[pf[w as usize] as usize] = j as u32;
                pf[w as usize] += 1;
            }
        }
        self.pocc = pocc;
    }

    #[cfg(test)]
    fn build(k: usize, var_start: &[u32], nsplit: &[u32], local: &[u32]) -> GOcc {
        let mc = nsplit.len();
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
        GOcc {
            nstart,
            nocc,
            pstart,
            pocc,
        }
    }
}

/// The greedy order of one component by the safe-prefix rule: Kahn's loop on the A-B rules.
/// Clause `j` has its `N` in `local[var_start[j]..nsplit[j]]` and its `P` in
/// `local[nsplit[j]..var_start[j + 1]]` (local update ids below `k`). With `A` the applied set,
/// applying `u` is unsafe iff some clause has `u` as its last unapplied `P` update and no `N`
/// update applied; any other update may come next, and the ranking below picks one. Clauses
/// from `learnt_from` on are learnt rules, which the ranking puts first (`usize::MAX`: none).
/// `occ` holds the occurrences of each update. With `REV` the pass runs on the mirrored rules
/// (`N` and `P` swapped), whose order, reversed, is an order for the rules themselves.
#[allow(clippy::too_many_arguments)]
fn greedy_run<const REV: bool>(
    k: usize,
    var_start: &[u32],
    nsplit: &[u32],
    local: &[u32],
    occ: &GOcc,
    learnt_from: usize,
    want_pairs: bool,
) -> Pass {
    let mc = nsplit.len();
    let nrange = |j: usize| {
        if REV {
            nsplit[j] as usize..var_start[j + 1] as usize
        } else {
            var_start[j] as usize..nsplit[j] as usize
        }
    };
    let prange = |j: usize| {
        if REV {
            var_start[j] as usize..nsplit[j] as usize
        } else {
            nsplit[j] as usize..var_start[j + 1] as usize
        }
    };
    let (nstart, nocc, pstart) = if REV {
        debug_assert_eq!(
            occ.pocc.len() as u32,
            occ.pstart[k],
            "the P lists are built"
        );
        (&occ.pstart, &occ.pocc, &occ.nstart)
    } else {
        (&occ.nstart, &occ.nocc, &occ.pstart)
    };
    let neg = |j: usize| &local[nrange(j)];
    let pos = |j: usize| &local[prange(j)];

    let mut applied = vec![false; k];
    let mut sat = vec![false; mc];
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
    // Per clause, while it is unsatisfied: two of its unapplied `P` updates are watched
    // (`watch[2 * j]` and `watch[2 * j + 1]`, each with `j` in its list `watchers`), and the
    // updates of its `P` before position `next[j]` of `local` other than those two are
    // applied. So a clause is visited when a watched update is applied, and has one unapplied
    // `P` update left (`last[j]`, then in `watch[2 * j]`) exactly when no other one is found
    // from `next[j]` on: the step at which an unapplied count would reach one.
    let mut watch = vec![0u32; 2 * mc];
    let mut next = vec![0u32; mc];
    let mut last = vec![false; mc];
    let mut watchers: Vec<Vec<u32>> = vec![Vec::new(); k];
    for j in 0..mc {
        let r = prange(j);
        match local[r.clone()] {
            [] => {}
            [w] => {
                blocking[w as usize] += 1;
                last[j] = true;
                watch[2 * j] = w;
            }
            [a, b, ..] => {
                watch[2 * j] = a;
                watch[2 * j + 1] = b;
                next[j] = r.start as u32 + 2;
                watchers[a as usize].push(j as u32);
                watchers[b as usize].push(j as u32);
            }
        }
    }
    // With `want_pairs`, per clause: the pair that it was satisfied with, an `N` update applied
    // while a `P` update was not, as a bucket of `Watch` (`a * k + b`, in the order of the
    // rules themselves; `NIL` for a clause left unsatisfied).
    let mut pairs = if want_pairs {
        vec![NIL; mc]
    } else {
        Vec::new()
    };
    // Updates that are in no unsatisfied `P` are always safe and never hurt: they go first,
    // smallest id first. The others are ranked by the learnt rules they satisfy (a learnt rule
    // asks for one of its knot early, and among many original rules one more would hardly move
    // the ranking), then by the clauses they satisfy, then by the unsatisfied clauses they are
    // in `P` of, then by id: the pick is the eligible update with the largest key. Up to
    // `LINEAR_PICK` updates a scan finds it. Beyond, two heaps hold lazy entries: an update is
    // pushed when its key or its eligibility changes, at most once per step, and an entry is
    // checked on pop. Every eligible update has an entry with its current key, so both find
    // the same update.
    let heaps = k > LINEAR_PICK;
    let mut free: BinaryHeap<Reverse<u32>> = BinaryHeap::new();
    let mut cand: BinaryHeap<(u32, u32, Reverse<u32>, Reverse<u32>)> = BinaryHeap::new();
    if heaps {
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
    }
    // Updates whose key changed in this step (heaps only), once each.
    let mut touched: Vec<u32> = Vec::new();
    let mut stamp = vec![u32::MAX; if heaps { k } else { 0 }];
    let mut order = Vec::with_capacity(k);
    while order.len() < k {
        let pick = if heaps {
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
            pick
        } else {
            // The smallest free update, else the largest key. An update in no unsatisfied `P`
            // is never blocked.
            let mut best: Option<(u32, u32, Reverse<u32>, Reverse<u32>)> = None;
            let mut free_pick = None;
            for u in 0..k {
                if applied[u] {
                    continue;
                }
                if unsat_p[u] == 0 {
                    free_pick = Some(u as u32);
                    break;
                }
                if blocking[u] == 0 {
                    let key = (
                        unsat_ln[u],
                        unsat_n[u],
                        Reverse(unsat_p[u]),
                        Reverse(u as u32),
                    );
                    if best.is_none_or(|b| key > b) {
                        best = Some(key);
                    }
                }
            }
            free_pick.or(best.map(|(.., Reverse(u))| u))
        };
        let Some(u) = pick else {
            break;
        };
        let ui = u as usize;
        let step = order.len() as u32;
        applied[ui] = true;
        order.push(u);
        for j in std::mem::take(&mut watchers[ui]) {
            let j = j as usize;
            if sat[j] {
                continue;
            }
            debug_assert!(!last[j], "the greedy applied an unsafe update");
            // `u` is one of the two watched updates: watch another one, else the other one is
            // the last.
            let slot = 2 * j + usize::from(watch[2 * j] != u);
            let end = prange(j).end;
            let mut p = next[j] as usize;
            while p < end && applied[local[p] as usize] {
                p += 1;
            }
            if p < end {
                let w = local[p];
                watch[slot] = w;
                next[j] = p as u32 + 1;
                watchers[w as usize].push(j as u32);
            } else {
                let w = watch[slot ^ 1];
                next[j] = end as u32;
                last[j] = true;
                watch[2 * j] = w;
                blocking[w as usize] += 1;
            }
        }
        for &j in &nocc[nstart[ui] as usize..nstart[ui + 1] as usize] {
            let j = j as usize;
            if sat[j] {
                continue;
            }
            sat[j] = true;
            for &w in neg(j) {
                unsat_n[w as usize] -= 1;
            }
            if j >= learnt_from {
                for &w in neg(j) {
                    unsat_ln[w as usize] -= 1;
                }
            }
            for &w in pos(j) {
                unsat_p[w as usize] -= 1;
            }
            // Some update of `P` is not applied yet: the greedy never applies the last one of an
            // unsatisfied clause. When it is the last one, it no longer blocks for this clause.
            if last[j] || want_pairs {
                let w = *pos(j)
                    .iter()
                    .find(|&&w| !applied[w as usize])
                    .expect("an update of P is left");
                if last[j] {
                    debug_assert_eq!(w, watch[2 * j], "the last update is the one watched");
                    blocking[w as usize] -= 1;
                }
                if want_pairs {
                    let (a, b) = if REV { (w, u) } else { (u, w) };
                    pairs[j] = a * k as u32 + b;
                }
            }
            if heaps {
                for &w in neg(j).iter().chain(pos(j)) {
                    let wi = w as usize;
                    if !applied[wi] && stamp[wi] != step {
                        stamp[wi] = step;
                        touched.push(w);
                    }
                }
            }
        }
        for w in touched.drain(..) {
            let wi = w as usize;
            if unsat_p[wi] == 0 {
                free.push(Reverse(w));
            } else if blocking[wi] == 0 {
                cand.push((unsat_ln[wi], unsat_n[wi], Reverse(unsat_p[wi]), Reverse(w)));
            }
        }
    }
    if order.len() == k {
        return Pass::Order(order);
    }
    let rest: Vec<u32> = (0..k as u32).filter(|&u| !applied[u as usize]).collect();
    // The blocking clauses of each update left, from one pass over the clauses (ascending, so
    // a strictly smaller key replaces the best so far).
    let mut best = vec![NIL; k];
    for j in 0..mc {
        if sat[j] || !last[j] {
            continue;
        }
        let w = watch[2 * j] as usize;
        let key = |j: usize| (pos(j).len(), neg(j).len());
        if best[w] == NIL || key(j) < key(best[w] as usize) {
            best[w] = j as u32;
        }
    }
    let blocker = rest
        .iter()
        .map(|&u| {
            let j = best[u as usize];
            assert!(j != NIL, "an update left at a dead end is blocked");
            j
        })
        .collect();
    Pass::Stuck(Stuck {
        prefix: order,
        rest,
        blocker,
        pairs,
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
    let rules = Rules::build(db, n, opts.threads)?;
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
    engine.stats.rules = active.len() as u64;
    // An update is in an active rule iff it has a count (those of an ignored rule are not).
    engine.stats.rule_updates = (0..n)
        .filter(|&u| rules.ncount[u] + rules.pcount[u] > 0)
        .count() as u64;
    match engine.run((0..n as u32).collect(), active, true) {
        Solved::Sat(order) => {
            debug_assert!(
                check_sequence(db, &order, n).is_ok(),
                "the exact search produced an invalid order"
            );
            Ok(AbOrder {
                levels: levels_on(&rules, &order, n),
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
            match engine.run(updates.clone(), rest, false) {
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

/// [`levels_from_order`] on the rules of [`Rules::build`], for an order that the search found:
/// the same levels, without decoding literals again. Panics if `order` is not a permutation of
/// the updates or breaks a rule.
fn levels_on(rules: &Rules, order: &[u32], n: usize) -> Levels {
    assert_eq!(
        order.len(),
        n,
        "the exact search produced an invalid order: not a permutation"
    );
    let mut pos = vec![u32::MAX; n];
    for (i, &u) in order.iter().enumerate() {
        assert!(
            pos[u as usize] == u32::MAX,
            "the exact search produced an invalid order: not a permutation"
        );
        pos[u as usize] = i as u32;
    }
    let val = if rules.masks.is_empty() {
        longest_chains_wide(rules, order, &pos)
    } else {
        longest_chains_masks(rules, order, &pos)
    };
    let num_levels = val.iter().copied().max().unwrap_or(0) as usize;
    let mut levels = vec![Vec::new(); num_levels];
    for (u, &lv) in val.iter().enumerate() {
        levels[num_levels - lv as usize].push(u as UpdateId);
    }
    Levels {
        level_of: val,
        levels,
    }
}

/// The earliest and the latest position of the `N` updates of rule `c` under `pos`, and the
/// latest of its `P` updates. Panics if the order breaks the rule.
fn spread(ns: &[u32], ps: &[u32], pos: &[u32], c: usize) -> (u32, u32, u32) {
    let (mut min_n, mut max_n) = (u32::MAX, 0);
    for &u in ns {
        let p = pos[u as usize];
        min_n = min_n.min(p);
        max_n = max_n.max(p);
    }
    let max_p = ps.iter().map(|&w| pos[w as usize]).max().unwrap_or(0);
    assert!(
        min_n < max_p,
        "the exact search produced an invalid order: the sequence makes clause {c} true"
    );
    (min_n, max_n, max_p)
}

/// One plus the longest chain of updates forced after each update (see [`levels_on`]), with
/// [`Rules::masks`]: the kept edges of all rules as one relation `after[u]` (the updates that
/// some rule keeps after `u` through its hub), gathered in one pass over the rules in order,
/// then the chains on the updates alone, latest first. A chain only goes through hubs, and a
/// hub's value is the largest value of its kept `P` updates, so the values are those of the
/// graph with the hubs.
fn longest_chains_masks(rules: &Rules, order: &[u32], pos: &[u32]) -> Vec<u32> {
    let n = order.len();
    // The updates before each position.
    let mut before = vec![[0u64; 2]; n + 1];
    for (i, &u) in order.iter().enumerate() {
        let mut b = before[i];
        b[(u >> 6) as usize] |= 1 << (u & 63);
        before[i + 1] = b;
    }
    let m = rules.masks.len();
    let threads = par_threads(rules.upd.len(), rules.threads);
    let after = if threads > 1 {
        // The union of the parts' relations, whatever the parts.
        par_parts(m, threads, |cs| kept_edges(rules, order, pos, &before, cs))
            .into_iter()
            .reduce(|mut a, b| {
                for (x, y) in a.iter_mut().zip(b) {
                    x[0] |= y[0];
                    x[1] |= y[1];
                }
                a
            })
            .expect("a part")
    } else {
        kept_edges(rules, order, pos, &before, 0..m)
    };
    let mut val = vec![0u32; n];
    for &u in order.iter().rev() {
        let best = bits2(after[u as usize]).map(|w| val[w]).max().unwrap_or(0);
        val[u as usize] = best + 1;
    }
    val
}

/// The kept edges of rules `cs` (see [`longest_chains_masks`]) as a relation: per update, the
/// updates that some of these rules keeps after it. `before[p]` holds the updates before
/// position `p`.
fn kept_edges(
    rules: &Rules,
    order: &[u32],
    pos: &[u32],
    before: &[[u64; 2]],
    cs: std::ops::Range<usize>,
) -> [[u64; 2]; MASK_UPDATES] {
    let mut after = [[0u64; 2]; MASK_UPDATES];
    for (c, mk) in cs.clone().zip(&rules.masks[cs]) {
        let (ns, ps) = (rules.neg(c as u32), rules.pos(c as u32));
        if ns.is_empty() {
            // Ignored (both polarities of an update): no edges.
            continue;
        }
        let min_p = ps.iter().map(|&w| pos[w as usize]).min().unwrap_or(0);
        let b = before[min_p as usize];
        let kept = [mk[0] & b[0], mk[1] & b[1]];
        let (kept_n, kept_p) = if kept != [0, 0] {
            // Rule 1: the `N` updates before all of `P`, and all of `P`.
            (kept, [mk[2], mk[3]])
        } else {
            let (min_n, max_n, max_p) = spread(ns, ps, pos, c);
            if max_n < max_p {
                // Rule 2: all of `N`, and the `P` updates after all of `N`.
                let a = before[max_n as usize + 1];
                ([mk[0], mk[1]], [mk[2] & !a[0], mk[3] & !a[1]])
            } else {
                // Rule 3: the earliest `N` update and the latest `P` update.
                let (x, w) = (order[min_n as usize], order[max_p as usize]);
                let mut kn = [0u64; 2];
                kn[(x >> 6) as usize] |= 1 << (x & 63);
                let mut kp = [0u64; 2];
                kp[(w >> 6) as usize] |= 1 << (w & 63);
                (kn, kp)
            }
        };
        for x in bits2(kept_n) {
            after[x][0] |= kept_p[0];
            after[x][1] |= kept_p[1];
        }
    }
    after
}

/// [`longest_chains_masks`] without the masks: the rules by the position at which their hub's
/// value is final, latest first.
fn longest_chains_wide(rules: &Rules, order: &[u32], pos: &[u32]) -> Vec<u32> {
    let n = order.len();
    let m = rules.mid.len();
    // The kept edges of each rule, as in `levels_from_order`: its kept `P` updates are those at
    // position `lo[c]` or later (all of them by rule 1, those after all of `N` by rule 2, the
    // latest one by rule 3), and every kept `N` update comes before position `at[c]`, at most
    // the earliest kept `P` update: the kept `N` updates are those before `at[c]` (rules 1 and
    // 2) or the earliest one alone (rule 3, `one[c]`; `NONE` otherwise).
    const NONE: u32 = u32::MAX;
    let mut lo = vec![0u32; m];
    let mut at = vec![NONE; m];
    let mut one = vec![NONE; m];
    let mut bucket = vec![0u32; n + 1];
    for c in 0..m {
        let (ns, ps) = (rules.neg(c as u32), rules.pos(c as u32));
        if ns.is_empty() {
            // Ignored (both polarities of an update): no edges.
            continue;
        }
        let (mut min_n, mut max_n) = (u32::MAX, 0);
        for &u in ns {
            let p = pos[u as usize];
            min_n = min_n.min(p);
            max_n = max_n.max(p);
        }
        let (mut min_p, mut max_p) = (u32::MAX, 0);
        for &w in ps {
            let p = pos[w as usize];
            min_p = min_p.min(p);
            max_p = max_p.max(p);
        }
        assert!(
            min_n < max_p,
            "the exact search produced an invalid order: the sequence makes clause {c} true"
        );
        let b = if min_n < min_p {
            min_p
        } else if max_n < max_p {
            lo[c] = max_n + 1;
            max_n + 1
        } else {
            one[c] = order[min_n as usize];
            lo[c] = max_p;
            max_p
        };
        at[c] = b;
        bucket[b as usize + 1] += 1;
    }
    // The rules by `at`, ascending index within each position.
    for i in 0..n {
        bucket[i + 1] += bucket[i];
    }
    let mut fill = bucket[..n].to_vec();
    let mut by_at = vec![0u32; bucket[n] as usize];
    for (c, &b) in at.iter().enumerate() {
        if b != NONE {
            by_at[fill[b as usize] as usize] = c as u32;
            fill[b as usize] += 1;
        }
    }
    drop(fill);

    // Longest chains, latest update first. An update's value is final once every later position
    // is done; a rule's hub value (the largest value of its kept `P` updates) is then final at
    // position `at[c]`, and goes to its kept `N` updates, which all come before.
    let mut val = vec![0u32; n];
    let mut best = vec![0u32; n];
    for p in (0..n).rev() {
        let u = order[p] as usize;
        val[u] = best[u] + 1;
        for &c in &by_at[bucket[p] as usize..bucket[p + 1] as usize] {
            let l = lo[c as usize];
            let mut hub = 0;
            for &w in rules.pos(c) {
                let v = if pos[w as usize] >= l {
                    val[w as usize]
                } else {
                    0
                };
                hub = hub.max(v);
            }
            let o = one[c as usize];
            if o != NONE {
                best[o as usize] = best[o as usize].max(hub);
            } else {
                let b = p as u32;
                for &x in rules.neg(c) {
                    let v = if pos[x as usize] < b { hub } else { 0 };
                    best[x as usize] = best[x as usize].max(v);
                }
            }
        }
    }
    val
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clause::Lit;

    /// The greedy pass with heaps only, one push per literal of each newly satisfied clause:
    /// the implementation before the pick by scan, which must give the same results.
    fn greedy_pass_reference(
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
            pairs: Vec::new(),
        })
    }

    /// xorshift64*.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) % n
        }
    }

    /// `m` random clauses on `k` updates, `N` and `P` disjoint, each of 1 to `side` updates.
    fn random_clauses(
        rng: &mut Rng,
        k: usize,
        m: usize,
        side: u64,
    ) -> (Vec<u32>, Vec<u32>, Vec<u32>) {
        let mut start = vec![0u32];
        let mut nsplit = Vec::new();
        let mut local = Vec::new();
        let mut mark = vec![usize::MAX; k];
        for j in 0..m {
            for half in 0..2 {
                let want = 1 + rng.below(side) as usize;
                let mut got = 0;
                let mut tries = 0;
                while got < want && tries < 8 * want {
                    tries += 1;
                    let u = rng.below(k as u64) as usize;
                    if mark[u] != j {
                        mark[u] = j;
                        local.push(u as u32);
                        got += 1;
                    }
                }
                if half == 0 {
                    nsplit.push(local.len() as u32);
                }
            }
            start.push(local.len() as u32);
        }
        (start, nsplit, local)
    }

    fn same(a: &Pass, b: &Pass) -> bool {
        match (a, b) {
            (Pass::Order(x), Pass::Order(y)) => x == y,
            (Pass::Stuck(x), Pass::Stuck(y)) => {
                x.prefix == y.prefix && x.rest == y.rest && x.blocker == y.blocker
            }
            _ => false,
        }
    }

    /// The pick by scan (up to `LINEAR_PICK` updates) and the deduplicated heaps (beyond) give
    /// the order, the dead end and the blockers of the reference, with and without learnt rules.
    #[test]
    fn greedy_pass_matches_reference() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let (mut orders, mut stuck) = (0, 0);
        for round in 0..3000 {
            let k = if round % 10 == 9 {
                LINEAR_PICK + 1 + rng.below(200) as usize
            } else {
                2 + rng.below(40) as usize
            };
            let m = 1 + rng.below(4 * k as u64) as usize;
            let side = 1 + rng.below(4);
            let (start, nsplit, local) = random_clauses(&mut rng, k, m, side);
            let learnt_from = match rng.below(3) {
                0 => usize::MAX,
                _ => rng.below(m as u64 + 1) as usize,
            };
            let a = greedy_pass(k, &start, &nsplit, &local, learnt_from);
            let b = greedy_pass_reference(k, &start, &nsplit, &local, learnt_from);
            assert!(same(&a, &b), "round {round}: k {k}, m {m}");
            match a {
                Pass::Order(_) => orders += 1,
                Pass::Stuck(_) => stuck += 1,
            }
        }
        assert!(
            orders > 300 && stuck > 300,
            "{orders} orders, {stuck} dead ends"
        );
    }

    /// A random permutation of `0..k`.
    fn shuffled(rng: &mut Rng, k: usize) -> Vec<u32> {
        let mut v: Vec<u32> = (0..k as u32).collect();
        for i in (1..k).rev() {
            let j = rng.below(i as u64 + 1) as usize;
            v.swap(i, j);
        }
        v
    }

    /// 64 random bits.
    fn bits64(rng: &mut Rng) -> u64 {
        (rng.below(1 << 32) << 32) | rng.below(1 << 32)
    }

    /// `m` random clauses on `n` updates (at least two): `N` and `P` disjoint and not empty, of
    /// 1 to `side` updates each, and with `wide` half of the `N` sides of 9 to 40 updates;
    /// literals in ascending update order.
    fn random_db(rng: &mut Rng, n: usize, m: usize, side: u64, wide: bool) -> ClauseDb {
        let mut db = ClauseDb::new();
        let mut mark = vec![usize::MAX; n];
        let mut lits = Vec::new();
        for j in 0..m {
            lits.clear();
            let wn = if wide && rng.below(2) == 0 {
                9 + rng.below(32)
            } else {
                1 + rng.below(side)
            };
            let wn = (wn as usize).min(n - 1);
            let wp = (1 + rng.below(side) as usize).min(n - wn);
            for (want, positive) in [(wn, false), (wp, true)] {
                let mut got = 0;
                while got < want {
                    let u = rng.below(n as u64) as usize;
                    if mark[u] != j {
                        mark[u] = j;
                        lits.push(Lit::new(u as u32, positive));
                        got += 1;
                    }
                }
            }
            lits.sort_unstable();
            db.push(&lits, j as u32);
        }
        db
    }

    /// [`random_clauses`] without the clauses that have an empty side.
    fn random_rules(
        rng: &mut Rng,
        k: usize,
        m: usize,
        side: u64,
    ) -> (Vec<u32>, Vec<u32>, Vec<u32>) {
        let (start, nsplit, local) = random_clauses(rng, k, m, side);
        let (mut s, mut ns, mut l) = (vec![0u32], Vec::new(), Vec::new());
        for j in 0..nsplit.len() {
            let (a, b, c) = (start[j] as usize, nsplit[j] as usize, start[j + 1] as usize);
            if a < b && b < c {
                l.extend_from_slice(&local[a..b]);
                ns.push(l.len() as u32);
                l.extend_from_slice(&local[b..c]);
                s.push(l.len() as u32);
            }
        }
        (s, ns, l)
    }

    #[test]
    fn transpose64_transposes() {
        let mut rng = Rng(0x0123_4567_89ab_cdef);
        for round in 0..200 {
            let mut a = [0u64; 64];
            for x in a.iter_mut() {
                *x = bits64(&mut rng);
                if round % 2 == 1 {
                    *x &= bits64(&mut rng) & bits64(&mut rng);
                }
            }
            let mut t = a;
            transpose64(&mut t);
            for (r, &row) in a.iter().enumerate() {
                for (c, &col) in t.iter().enumerate() {
                    assert_eq!(col >> r & 1, row >> c & 1, "round {round}: ({r}, {c})");
                }
            }
        }
    }

    /// A clause with its updates ascending, each once, takes the fast path of [`Rules::build`];
    /// the general path reads the same clause with a literal repeated and gives the same rules.
    /// In any literal order, the sides hold the same updates.
    #[test]
    fn rules_build_paths_agree() {
        let mut rng = Rng(0x3c6e_f372_fe94_f82b);
        for round in 0..400 {
            let n = 2 + rng.below(if round % 4 == 0 { 300 } else { 127 }) as usize;
            let m = 1 + rng.below(80) as usize;
            let side = 1 + rng.below(5);
            let db = random_db(&mut rng, n, m, side, round % 2 == 0);
            let mut twin = ClauseDb::new();
            let mut mixed = ClauseDb::new();
            for c in 0..m {
                let lits = db.clause(c);
                let mut t = lits.to_vec();
                t.push(lits[rng.below(lits.len() as u64) as usize]);
                twin.push(&t, c as u32);
                let order = shuffled(&mut rng, lits.len());
                let s: Vec<Lit> = order.iter().map(|&i| lits[i as usize]).collect();
                mixed.push(&s, c as u32);
            }
            let a = Rules::build(&db, n, 0).expect("valid clauses");
            let b = Rules::build(&twin, n, 0).expect("valid clauses");
            assert_eq!(a.start, b.start, "round {round}");
            assert_eq!(a.mid, b.mid, "round {round}");
            assert_eq!(a.upd, b.upd, "round {round}");
            assert_eq!(a.masks, b.masks, "round {round}");
            assert_eq!(a.ncount, b.ncount, "round {round}");
            assert_eq!(a.pcount, b.pcount, "round {round}");
            assert_eq!(a.masks.is_empty(), n > MASK_UPDATES, "round {round}");
            let s = Rules::build(&mixed, n, 0).expect("valid clauses");
            let sorted = |x: &[u32]| {
                let mut v = x.to_vec();
                v.sort_unstable();
                v
            };
            for c in 0..m as u32 {
                assert_eq!(sorted(s.neg(c)), a.neg(c), "round {round}: clause {c}");
                assert_eq!(sorted(s.pos(c)), a.pos(c), "round {round}: clause {c}");
            }
            assert_eq!(s.masks, a.masks, "round {round}");
            assert_eq!(s.ncount, a.ncount, "round {round}");
            assert_eq!(s.pcount, a.pcount, "round {round}");
        }
    }

    /// The threaded build gives the rules of the one-thread build when every clause is usual,
    /// and gives up when one is not.
    #[test]
    fn rules_build_threads_agree() {
        let mut rng = Rng(0x7f4a_7c15_9e37_79b9);
        for round in 0..300 {
            let n = 2 + rng.below(if round % 4 == 0 { 300 } else { 127 }) as usize;
            let m = 1 + rng.below(300) as usize;
            let side = 1 + rng.below(6);
            let db = random_db(&mut rng, n, m, side, round % 2 == 0);
            let threads = 2 + rng.below(5) as usize;
            let (one, par) = if n <= MASK_UPDATES {
                (
                    Rules::build_with::<true>(&db, n),
                    Rules::build_par::<true>(&db, n, threads),
                )
            } else {
                (
                    Rules::build_with::<false>(&db, n),
                    Rules::build_par::<false>(&db, n, threads),
                )
            };
            assert_eq!(par, Some(one.expect("valid clauses")), "round {round}");
            // A repeated literal in one clause: not usual.
            let mut twin = ClauseDb::new();
            let bad = rng.below(m as u64) as usize;
            for c in 0..m {
                let mut t = db.clause(c).to_vec();
                if c == bad {
                    t.push(t[0]);
                }
                twin.push(&t, c as u32);
            }
            assert_eq!(
                Rules::build_par::<false>(&twin, n, threads),
                None,
                "round {round}"
            );
        }
    }

    /// A pass uses one thread below `2 * PAR_LITS` literals or with a cap of one, else one per
    /// `PAR_LITS` literals, at most the cap and 8.
    #[test]
    fn par_threads_caps() {
        assert_eq!(par_threads(2 * PAR_LITS - 1, 0), 1);
        assert_eq!(par_threads(64 * PAR_LITS, 1), 1);
        assert_eq!(par_threads(2 * PAR_LITS, 4), 2);
        assert_eq!(par_threads(3 * PAR_LITS - 1, 4), 2);
        assert_eq!(par_threads(5 * PAR_LITS, 4), 4);
        assert_eq!(par_threads(64 * PAR_LITS, 16), 8);
        let all = std::thread::available_parallelism().map_or(1, |p| p.get());
        assert_eq!(par_threads(64 * PAR_LITS, 0), all.min(8));
    }

    /// The passes that use several threads on large inputs give the results of one thread on
    /// any input when made to use them.
    #[test]
    fn threads_change_no_result() {
        let mut rng = Rng(0x2545_f491_4f6c_dd1d);
        let (mut orders, mut proofs) = (0, 0);
        for round in 0..240 {
            // Past `MASK_UPDATES` updates, few rules: random rules that make long searches
            // are as rare as they are slow.
            let (n, m) = if round % 8 == 0 {
                let n = MASK_UPDATES + 1 + rng.below(30) as usize;
                (n, 1 + rng.below(n as u64) as usize)
            } else {
                let n = 3 + rng.below(40) as usize;
                (n, 1 + rng.below(6 * n as u64) as usize)
            };
            let side = 1 + rng.below(4);
            let db = random_db(&mut rng, n, m, side, round % 3 == 0);
            for search in [AbSearch::Solver, AbSearch::Learn] {
                // A conflict budget: a few small random rule sets take the solver minutes.
                let opts = AbOptions {
                    search,
                    max_conflicts: 20_000,
                    ..AbOptions::default()
                };
                let one = synthesize_ab(&db, n, &opts);
                TEST_THREADS.with(|t| t.set(2 + round % 3));
                let par = synthesize_ab(&db, n, &opts);
                TEST_THREADS.with(|t| t.set(0));
                assert_eq!(one, par, "round {round}: {search:?}");
                match one {
                    Ok(_) => orders += 1,
                    Err(AbError::Unsatisfiable { .. }) => proofs += 1,
                    Err(_) => {}
                }
            }
        }
        assert!(
            orders > 50 && proofs > 50,
            "{orders} orders, {proofs} proofs"
        );
    }

    /// Both ways of [`n_rows`] (bit by bit, and by block transposes) give each update's hubs.
    #[test]
    fn n_rows_lists_the_hubs_of_each_update() {
        let mut rng = Rng(0xa54f_f53a_5f1d_36f1);
        let (mut scatter, mut blocks) = (0, 0);
        for round in 0..400 {
            let n = 2 + rng.below(127) as usize;
            let m = 1 + rng.below(300) as usize;
            let side = 1 + rng.below(4);
            let db = random_db(&mut rng, n, m, side, round % 2 == 1);
            let rules = Rules::build(&db, n, 0).expect("valid clauses");
            let clauses: Vec<u32> = (0..m as u32).filter(|_| rng.below(4) != 0).collect();
            if clauses.is_empty() {
                continue;
            }
            let (rows, words) = n_rows(&rules, &clauses);
            assert_eq!(words, clauses.len().div_ceil(64));
            let mut want = vec![0u64; MASK_UPDATES * words];
            for (j, &c) in clauses.iter().enumerate() {
                for &u in rules.neg(c) {
                    want[u as usize * words + j / 64] |= 1 << (j % 64);
                }
            }
            assert_eq!(rows, want, "round {round}");
            let total: usize = clauses.iter().map(|&c| rules.neg(c).len()).sum();
            if total * 4 < clauses.len() * 36 {
                scatter += 1;
            } else {
                blocks += 1;
            }
        }
        assert!(
            scatter > 100 && blocks > 100,
            "{scatter} by bits, {blocks} by blocks"
        );
    }

    /// On random subproblems (some updates peeled, the clauses that hold them satisfied, and a
    /// few more), [`tarjan_stringent`] finds the components of [`tarjan`] on the graph of what is
    /// left, the masks ([`tarjan_masks`] and [`hub_comps`]) give the components of
    /// [`stringent_comps`], and [`strongly_connected`] says whether one component holds every
    /// update left.
    #[test]
    fn stringent_components_agree() {
        let mut rng = Rng(0xbb67_ae85_84ca_a73b);
        let (mut one, mut many) = (0, 0);
        for round in 0..1500 {
            let n = 2 + rng.below(127) as usize;
            let m = 1 + rng.below(3 * n as u64) as usize;
            let side = 1 + rng.below(4);
            let db = random_db(&mut rng, n, m, side, round % 4 == 3);
            let rules = Rules::build(&db, n, 0).expect("valid clauses");
            let updates: Vec<u32> = if round % 2 == 0 {
                (0..n as u32).collect()
            } else {
                (0..n as u32).filter(|_| rng.below(5) != 0).collect()
            };
            let k = updates.len();
            if k == 0 {
                continue;
            }
            let mut loc = vec![u32::MAX; n];
            for (i, &u) in updates.iter().enumerate() {
                loc[u as usize] = i as u32;
            }
            let clauses: Vec<u32> = (0..m as u32)
                .filter(|&c| rules.all(c).iter().all(|&u| loc[u as usize] != u32::MAX))
                .collect();
            let mc = clauses.len();
            let removed: Vec<bool> = (0..k)
                .map(|_| round % 3 == 0 && rng.below(6) == 0)
                .collect();
            let sat: Vec<bool> = clauses
                .iter()
                .map(|&c| {
                    rules
                        .all(c)
                        .iter()
                        .any(|&u| removed[loc[u as usize] as usize])
                        || (round % 5 == 0 && rng.below(8) == 0)
                })
                .collect();
            let mut deg = vec![0u32; n];
            for (j, &c) in clauses.iter().enumerate() {
                if !sat[j] {
                    for &u in rules.neg(c) {
                        deg[u as usize] += 1;
                    }
                }
            }
            let mut occ = Occ::default();
            occ.build(&rules, &loc, &updates, &clauses, &sat, &deg, true);

            // The graph of what is left: its updates, then its hubs, in their order.
            let mut id = vec![u32::MAX; k + mc];
            let mut nodes = 0u32;
            for (v, slot) in id.iter_mut().enumerate() {
                if if v < k { !removed[v] } else { !sat[v - k] } {
                    *slot = nodes;
                    nodes += 1;
                }
            }
            let (mut offsets, mut targets) = (vec![0u32], Vec::new());
            for v in 0..k + mc {
                if id[v] == u32::MAX {
                    continue;
                }
                if v < k {
                    targets.extend(occ.nocc(v).iter().map(|&j| id[k + j as usize]));
                } else {
                    let ps = rules.pos(clauses[v - k]);
                    targets.extend(ps.iter().map(|&w| id[loc[w as usize] as usize]));
                }
                offsets.push(targets.len() as u32);
            }
            let mut tj = TarjanBuf::default();
            let tcount = tarjan(nodes as usize, &offsets, &targets, &mut tj);
            let comps = tarjan_stringent(&rules, &loc, &clauses, &occ, &removed, &sat);
            assert_eq!(comps.count, tcount, "round {round}");
            for (v, &i) in id.iter().enumerate() {
                let want = if i == u32::MAX {
                    u32::MAX
                } else {
                    tj.comp[i as usize]
                };
                assert_eq!(comps.comp[v], want, "round {round}: node {v}");
            }
            for j in (0..mc).filter(|&j| !sat[j]) {
                let h = comps.comp[k + j];
                let out = rules
                    .all(clauses[j])
                    .iter()
                    .any(|&u| comps.comp[loc[u as usize] as usize] != h);
                assert_eq!(comps.external[j], out, "round {round}: clause {j}");
            }

            let (count, ucomp, hcomp, external) =
                stringent_comps(&rules, &loc, &clauses, &occ, &removed, &sat);
            let (mucomp, mcount) = tarjan_masks(&rules, &loc, &updates, &clauses, &removed, &sat);
            let (mhcomp, mexternal) =
                hub_comps(&rules, &loc, &updates, &clauses, &sat, &mucomp, mcount);
            assert_eq!(mcount as usize, count, "round {round}");
            assert_eq!(mucomp, ucomp, "round {round}");
            assert_eq!(mhcomp, hcomp, "round {round}");
            for j in (0..mc).filter(|&j| !sat[j]) {
                assert_eq!(mexternal[j], external[j], "round {round}: clause {j}");
            }
            let mut rest = [0u64; 2];
            for (i, &u) in updates.iter().enumerate() {
                if !removed[i] {
                    rest[(u >> 6) as usize] |= 1 << (u & 63);
                }
            }
            if rest[0].count_ones() + rest[1].count_ones() >= 2 {
                let whole = count == 1;
                let sc = strongly_connected(&rules, &clauses, &sat, rest);
                assert_eq!(sc, whole, "round {round}");
                if whole {
                    one += 1;
                } else {
                    many += 1;
                }
            }
        }
        assert!(
            one > 100 && many > 100,
            "{one} with one component, {many} with more"
        );
    }

    /// [`levels_on`] gives the levels of [`levels_from_order`], also with clauses that repeat a
    /// literal, list it out of order, or hold both polarities of an update.
    #[test]
    fn levels_on_matches_levels_from_order() {
        let mut rng = Rng(0x6a09_e667_f3bc_c908);
        for round in 0..1000 {
            let n = 2 + rng.below(if round % 10 == 9 { 300 } else { 60 }) as usize;
            let m = 1 + rng.below(3 * n as u64) as usize;
            let side = 1 + rng.below(4);
            let base = random_db(&mut rng, n, m, side, round % 4 == 3);
            let order = shuffled(&mut rng, n);
            let mut pos = vec![0u32; n];
            for (i, &u) in order.iter().enumerate() {
                pos[u as usize] = i as u32;
            }
            // Each clause as it is if the order keeps its rule, else mirrored (then it does).
            let mut db = ClauseDb::new();
            for c in 0..m {
                let lits = base.clause(c);
                let first_n = lits
                    .iter()
                    .filter(|l| l.is_negative())
                    .map(|l| pos[l.update() as usize])
                    .min();
                let last_p = lits
                    .iter()
                    .filter(|l| l.is_positive())
                    .map(|l| pos[l.update() as usize])
                    .max();
                let mut v: Vec<Lit> = if first_n < last_p {
                    lits.to_vec()
                } else {
                    lits.iter().map(|l| l.negated()).collect()
                };
                if rng.below(10) == 0 {
                    v.push(v[0]);
                }
                if rng.below(10) == 0 {
                    v.reverse();
                }
                if rng.below(20) == 0 {
                    v.push(v[0].negated());
                }
                db.push(&v, c as u32);
            }
            let rules = Rules::build(&db, n, 0).expect("valid clauses");
            let want = levels_from_order(&db, &order, n).expect("the order keeps every rule");
            assert_eq!(levels_on(&rules, &order, n), want, "round {round}");
        }
    }

    /// The mirrored greedy pass is the forward pass on the clauses with `N` and `P` swapped.
    #[test]
    fn mirrored_greedy_is_forward_on_swapped_sides() {
        let mut rng = Rng(0x510e_527f_ade6_82d1);
        for round in 0..2000 {
            let k = if round % 10 == 9 {
                LINEAR_PICK + 1 + rng.below(100) as usize
            } else {
                2 + rng.below(40) as usize
            };
            let m = 1 + rng.below(4 * k as u64) as usize;
            let side = 1 + rng.below(4);
            let (start, nsplit, local) = random_clauses(&mut rng, k, m, side);
            let learnt_from = match rng.below(3) {
                0 => usize::MAX,
                _ => rng.below(m as u64 + 1) as usize,
            };
            let mut mlocal = Vec::with_capacity(local.len());
            let mut msplit = Vec::with_capacity(m);
            for j in 0..m {
                mlocal.extend_from_slice(&local[nsplit[j] as usize..start[j + 1] as usize]);
                msplit.push(mlocal.len() as u32);
                mlocal.extend_from_slice(&local[start[j] as usize..nsplit[j] as usize]);
            }
            let occ = GOcc::build(k, &start, &nsplit, &local);
            let a = greedy_run::<true>(k, &start, &nsplit, &local, &occ, learnt_from, false);
            let b = greedy_pass(k, &start, &msplit, &mlocal, learnt_from);
            assert!(same(&a, &b), "round {round}: k {k}, m {m}");
        }
    }

    /// The counters of [`Active`] recomputed from the applied set, the hot list and `lo`, and
    /// no active rule broken by the applied prefix.
    fn check_active(st: &Active, refat: &[u32]) {
        let k = st.k;
        let mut blocking = vec![0u32; k];
        let mut lnu = vec![0u32; k];
        for r in 0..st.rule.len() {
            let (n, p) = (st.neg(r), st.pos(r));
            let napp = n.iter().filter(|&&u| st.applied[u as usize]).count() as u32;
            let left: Vec<u32> = p
                .iter()
                .copied()
                .filter(|&w| !st.applied[w as usize])
                .collect();
            assert_eq!(st.napp[r], napp, "rule {r}");
            assert_eq!(st.punapp[r], left.len() as u32, "rule {r}");
            assert_eq!(st.pxor[r], left.iter().fold(0, |x, &w| x ^ w), "rule {r}");
            if napp == 0 && left.len() == 1 {
                blocking[left[0] as usize] += 1;
            }
            if napp == 0 && st.rule[r] == LEARNT {
                for &u in n {
                    lnu[u as usize] += 1;
                }
            }
            if left.is_empty() {
                let last = p.iter().map(|&w| st.tpos[w as usize]).max().expect("P");
                assert!(
                    n.iter()
                        .any(|&u| st.applied[u as usize] && st.tpos[u as usize] < last),
                    "rule {r} is broken"
                );
            }
        }
        assert_eq!(st.blocking, blocking);
        assert_eq!(st.lnu, lnu);
        assert_eq!(st.applied.iter().filter(|&&a| a).count(), st.trail.len());
        for (i, &u) in st.trail.iter().enumerate() {
            assert!(st.applied[u as usize] && st.tpos[u as usize] == i as u32);
        }
        for u in 0..k {
            assert!(st.lnu[u] == 0 || (st.inhot[u] && st.hot.contains(&(u as u32))));
        }
        assert!(refat[..st.lo].iter().all(|&u| st.applied[u as usize]));
    }

    /// [`Active::pick`] by a scan of every update.
    fn pick_reference(st: &Active, refpos: &[u32]) -> Option<u32> {
        let free = |u: &usize| !st.applied[*u] && st.blocking[*u] == 0;
        if st.learnt_first {
            let best = (0..st.k)
                .filter(free)
                .filter(|&u| st.lnu[u] > 0)
                .max_by_key(|&u| (st.lnu[u], Reverse(refpos[u])));
            if let Some(u) = best {
                return Some(u as u32);
            }
        }
        (0..st.k)
            .filter(free)
            .min_by_key(|&u| refpos[u])
            .map(|u| u as u32)
    }

    /// A knot: its updates, the `P` of its learnt rule, and its blockers.
    type Knot = (Vec<u32>, Vec<u32>, Vec<u32>);

    /// [`Active::knots_earliest`] from its definition: for `t` from 0 up, the greatest set of
    /// unapplied updates that each have a blocker with `from <= t` and its `N` in the set, until
    /// one is not empty; its updates' blockers, and the sink components of the waiting graph.
    fn knots_reference(st: &Active) -> (usize, Vec<Knot>) {
        let k = st.k;
        // Every blocker of each unapplied update, with `from`, from the applied set alone.
        let mut ent: Vec<(u32, u32, u32)> = Vec::new();
        for u in (0..k as u32).filter(|&u| !st.applied[u as usize]) {
            for r in 0..st.rule.len() {
                let p = st.pos(r);
                if p.contains(&u)
                    && p.iter().all(|&w| w == u || st.applied[w as usize])
                    && st.neg(r).iter().all(|&x| !st.applied[x as usize])
                {
                    let from = p
                        .iter()
                        .filter(|&&w| w != u)
                        .map(|&w| st.tpos[w as usize] + 1)
                        .max()
                        .unwrap_or(0);
                    ent.push((u, r as u32, from));
                }
            }
        }
        for t in 0..=st.trail.len() as u32 {
            let usable = |inside: &[bool], u: u32| {
                ent.iter()
                    .filter(|&&(o, r, f)| {
                        o == u && f <= t && st.neg(r as usize).iter().all(|&x| inside[x as usize])
                    })
                    .map(|&(_, r, _)| r)
                    .collect::<Vec<u32>>()
            };
            let mut inside: Vec<bool> = st.applied.iter().map(|&a| !a).collect();
            loop {
                let out: Vec<u32> = (0..k as u32)
                    .filter(|&u| inside[u as usize] && usable(&inside, u).is_empty())
                    .collect();
                if out.is_empty() {
                    break;
                }
                for u in out {
                    inside[u as usize] = false;
                }
            }
            let members: Vec<u32> = (0..k as u32).filter(|&u| inside[u as usize]).collect();
            if members.is_empty() {
                continue;
            }
            let blocker: Vec<u32> = members
                .iter()
                .map(|&u| {
                    let rank = |r: &u32| {
                        let r = *r as usize;
                        (st.pos(r).len(), st.neg(r).len(), st.rank[r])
                    };
                    usable(&inside, u)
                        .into_iter()
                        .min_by_key(rank)
                        .expect("a blocker")
                })
                .collect();
            let mut local = vec![u32::MAX; k];
            for (li, &u) in members.iter().enumerate() {
                local[u as usize] = li as u32;
            }
            let (mut offsets, mut targets) = (vec![0u32], Vec::new());
            for &c in &blocker {
                targets.extend(st.neg(c as usize).iter().map(|&a| local[a as usize]));
                offsets.push(targets.len() as u32);
            }
            let mut tj = TarjanBuf::default();
            let count = tarjan(members.len(), &offsets, &targets, &mut tj);
            let mut knots = Vec::new();
            for c in 0..count {
                let lis: Vec<usize> = (0..members.len()).filter(|&li| tj.comp[li] == c).collect();
                let sink = lis.iter().all(|&li| {
                    targets[offsets[li] as usize..offsets[li + 1] as usize]
                        .iter()
                        .all(|&x| tj.comp[x as usize] == c)
                });
                if !sink {
                    continue;
                }
                let mut b: Vec<u32> = lis
                    .iter()
                    .flat_map(|&li| {
                        let u = members[li];
                        st.pos(blocker[li] as usize)
                            .iter()
                            .copied()
                            .filter(move |&w| w != u)
                    })
                    .collect();
                b.sort_unstable();
                b.dedup();
                knots.push((
                    lis.iter().map(|&li| members[li]).collect(),
                    b,
                    lis.iter().map(|&li| blocker[li]).collect(),
                ));
            }
            return (t as usize, knots);
        }
        panic!("the dead end is doomed");
    }

    /// Whether some order of `0..k` keeps the rules `rules` of `cl`, by trying every one.
    fn has_order(k: usize, cl: &Local, rules: &[u32]) -> bool {
        let mut perm: Vec<u32> = (0..k as u32).collect();
        let mut pos = vec![0u32; k];
        loop {
            for (i, &u) in perm.iter().enumerate() {
                pos[u as usize] = i as u32;
            }
            if rules.iter().all(|&j| cl.satisfied(j as usize, &pos)) {
                return true;
            }
            let Some(i) = (0..k - 1).rev().find(|&i| perm[i] < perm[i + 1]) else {
                return false;
            };
            let j = (i + 1..k)
                .rev()
                .find(|&j| perm[j] > perm[i])
                .expect("a larger one");
            perm.swap(i, j);
            perm[i + 1..].reverse();
        }
    }

    /// The learn search's moves on [`Active`] (rounds, dead ends with their knots learnt, and
    /// backjumps): its counters, its pick and its knots match their references, and the proofs
    /// it ends with hold.
    #[test]
    fn active_matches_references() {
        let mut rng = Rng(0x9b05_688c_2b3e_6c1f);
        let mut s = Scratch::default();
        let (mut dead, mut proofs, mut orders, mut rounds) = (0, 0, 0, 0);
        for round in 0..1500 {
            let k = 2 + rng.below(if round % 5 == 4 { 50 } else { 12 }) as usize;
            let m0 = 1 + rng.below(3 * k as u64) as usize;
            let side = 1 + rng.below(3);
            let (start, nsplit, local) = random_rules(&mut rng, k, m0, side);
            let m = nsplit.len();
            if m == 0 {
                continue;
            }
            let cl = Local {
                cstart: &start,
                nsplit: &nsplit,
                local: &local,
            };
            let mut st = Active::new(k, round % 4 != 0);
            let mut refat = shuffled(&mut rng, k);
            let mut refpos = vec![0u32; k];
            for (i, &u) in refat.iter().enumerate() {
                refpos[u as usize] = i as u32;
            }
            let mut active = vec![false; m];
            for (j, on) in active.iter_mut().enumerate() {
                if rng.below(3) == 0 {
                    *on = true;
                    st.add(cl.neg(j), cl.pos(j), j as u32, &[]);
                }
            }
            for _ in 0..100 {
                loop {
                    check_active(&st, &refat);
                    let want = pick_reference(&st, &refpos);
                    let got = st.pick(&refpos, &refat);
                    assert_eq!(got, want, "round {round}");
                    match got {
                        Some(u) => st.apply(u),
                        None => break,
                    }
                }
                if st.trail.len() == k {
                    let mut pos = vec![0u32; k];
                    for (i, &u) in st.trail.iter().enumerate() {
                        pos[u as usize] = i as u32;
                    }
                    let broken = broken_rules(&cl, &active, &pos);
                    if broken.is_empty() {
                        assert!((0..m).all(|j| cl.satisfied(j, &pos)));
                        orders += 1;
                        break;
                    }
                    rounds += 1;
                    let first = st.rule.len();
                    for &j in &broken {
                        active[j as usize] = true;
                        st.add(cl.neg(j as usize), cl.pos(j as usize), j, &[]);
                    }
                    refat.clone_from(&st.trail);
                    for (i, &u) in refat.iter().enumerate() {
                        refpos[u as usize] = i as u32;
                    }
                    st.lo = 0;
                    st.repair(first, false);
                    continue;
                }
                dead += 1;
                let (nk, t) = st.knots_earliest(&mut s);
                let (rt, knots) = knots_reference(&st);
                assert_eq!((nk, t), (knots.len(), rt), "round {round}");
                for (i, (a, b, why)) in knots.iter().enumerate() {
                    assert_eq!(s.knot_a(i), &a[..], "round {round}: knot {i}");
                    assert_eq!(s.knot_b(i), &b[..], "round {round}: knot {i}");
                    assert_eq!(s.knot_why(i), &why[..], "round {round}: knot {i}");
                }
                if let Some(i) = (0..nk).find(|&i| s.knot_b(i).is_empty()) {
                    let proof = st.unwind(s.knot_why(i));
                    assert!(proof.iter().all(|&j| active[j as usize]));
                    if k <= 7 {
                        assert!(!has_order(k, &cl, &proof), "round {round}: {proof:?}");
                    }
                    proofs += 1;
                    break;
                }
                let first = st.rule.len();
                for i in 0..nk {
                    st.add(s.knot_a(i), s.knot_b(i), LEARNT, s.knot_why(i));
                }
                st.repair(first, true);
                if rng.below(4) == 0 {
                    let back = rng.below(st.trail.len() as u64 + 1) as usize;
                    st.backjump(back);
                }
            }
        }
        assert!(
            dead > 1000 && proofs > 100 && orders > 100 && rounds > 100,
            "{dead} dead ends, {proofs} proofs, {orders} orders, {rounds} rounds"
        );
    }

    /// [`Watch::broken`] finds the rules of [`broken_rules`] over a run of orders, with rules
    /// turning active between them and broken ones left inactive (checked again with the next
    /// order), also on a watch seeded from another one before or after that one's first check.
    #[test]
    fn watch_matches_broken_rules() {
        let mut rng = Rng(0x1f83_d9ab_fb41_bd6b);
        for round in 0..1000 {
            let k = 2 + rng.below(40) as usize;
            let m0 = 1 + rng.below(4 * k as u64) as usize;
            let side = 1 + rng.below(4);
            let (start, nsplit, local) = random_rules(&mut rng, k, m0, side);
            let m = nsplit.len();
            if m == 0 {
                continue;
            }
            let cl = Local {
                cstart: &start,
                nsplit: &nsplit,
                local: &local,
            };
            let initial =
                |rng: &mut Rng| -> Vec<bool> { (0..m).map(|_| rng.below(4) == 0).collect() };
            let mut w = Watch::new(k, m).expect("few updates");
            let active = initial(&mut rng);
            if rng.below(2) == 0 {
                // Watched from the start, as from the greedy order's pairs: any pair of a rule's
                // `N` and `P` updates, or none, and none for an active rule (the greedy order
                // leaves the rules unsatisfied that the learn search starts with as active).
                let pairs: Vec<u32> = (0..m)
                    .map(|j| {
                        let (ns, ps) = (cl.neg(j), cl.pos(j));
                        if active[j] || rng.below(4) == 0 {
                            NIL
                        } else {
                            let a = ns[rng.below(ns.len() as u64) as usize];
                            let b = ps[rng.below(ps.len() as u64) as usize];
                            a * k as u32 + b
                        }
                    })
                    .collect();
                w.plant(&pairs);
            }
            let first = (w, active, shuffled(&mut rng, k));
            let mut dirs = vec![first];
            let seed_at = rng.below(4);
            for step in 0..10 {
                if step == seed_at {
                    let mut w = Watch::new(k, m).expect("few updates");
                    w.seed(&dirs[0].0, &dirs[0].1);
                    let order = dirs[0].2.clone();
                    dirs.push((w, initial(&mut rng), order));
                }
                for (w, active, order) in dirs.iter_mut() {
                    // The next order: a few swaps of neighbours, or a new one.
                    if rng.below(4) == 0 {
                        *order = shuffled(&mut rng, k);
                    } else {
                        for _ in 0..1 + rng.below(4) {
                            let i = rng.below(k as u64 - 1) as usize;
                            order.swap(i, i + 1);
                        }
                    }
                    let mut pos = vec![0u32; k];
                    for (i, &u) in order.iter().enumerate() {
                        pos[u as usize] = i as u32;
                    }
                    let got = w.broken(&cl, active, &pos, order);
                    let want = broken_rules(&cl, active, &pos);
                    assert_eq!(got, want, "round {round}, step {step}");
                    for &j in &got {
                        if rng.below(2) == 0 {
                            active[j as usize] = true;
                        } else {
                            w.fresh.push(j);
                        }
                    }
                }
            }
        }
    }
}
