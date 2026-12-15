//! Per-worker symbolic context and guarded values (design.md, section 6).
//!
//! A [`Ctx`] owns the BDD manager of one worker thread and the map between update ids and the
//! manager's local variables. It is reset between tasks, so every task starts with an empty
//! manager and allocates variables only for the updates it meets (or, in an IGP run with the
//! boundary order, for the updates the run predicts it will meet; see [`crate::igp::VarOrder`]).
//!
//! A variable goes on top of the order when it is allocated, so the sequence of first `lit`
//! calls fixes the order. Nothing here depends on which variable is closer to the root. Cubes
//! from `isop` are sorted before they leave this module, and the clauses of one violation are
//! sorted too, so the output depends only on the cover.

use cursor_bdd::{Bdd, Manager, Var, Visit};
use cursor_model::{Presence, UpdateId};
use cursor_rules::{ClauseDb, Lit};
use smallvec::SmallVec;

/// Marker for "no variable allocated" in [`VarMap`].
const NONE: u32 = u32::MAX;

/// Update id <-> manager-local variable, allocated on first use.
///
/// Resetting costs O(variables used), not O(number of updates): only the slots of the updates
/// that were touched are cleared.
#[derive(Clone, Debug)]
pub struct VarMap {
    /// Per update: its variable, or [`NONE`].
    var_of: Vec<u32>,
    /// Per variable (in allocation order, which is the manager's numbering): its update.
    update_of: Vec<UpdateId>,
    /// Per variable: the positive literal, so that a literal costs one array access.
    pos: Vec<Bdd>,
}

impl VarMap {
    /// An empty map for `num_updates` updates.
    pub fn new(num_updates: usize) -> VarMap {
        VarMap {
            var_of: vec![NONE; num_updates],
            update_of: Vec::new(),
            pos: Vec::new(),
        }
    }

    /// Forgets every variable. Must go together with a reset of the manager.
    pub fn reset(&mut self) {
        for &u in &self.update_of {
            self.var_of[u as usize] = NONE;
        }
        self.update_of.clear();
        self.pos.clear();
    }

    /// Number of updates the map was created for.
    pub fn num_updates(&self) -> usize {
        self.var_of.len()
    }

    /// Number of variables allocated since the last reset.
    pub fn num_vars(&self) -> usize {
        self.update_of.len()
    }

    /// The variable of update `u`, if one has been allocated.
    pub fn var_of(&self, u: UpdateId) -> Option<Var> {
        match self.var_of[u as usize] {
            NONE => None,
            v => Some(v),
        }
    }

    /// The update of variable `v`, if `v` was allocated through this map.
    pub fn update_of(&self, v: Var) -> Option<UpdateId> {
        self.update_of.get(v as usize).copied()
    }

    /// The variables allocated so far with their updates, in allocation order.
    pub fn allocated(&self) -> impl Iterator<Item = (Var, UpdateId)> + '_ {
        self.update_of
            .iter()
            .enumerate()
            .map(|(v, &u)| (v as Var, u))
    }

    /// The positive literal of update `u`, allocating its variable on first use.
    #[inline]
    fn pos_lit(&mut self, mgr: &mut Manager, u: UpdateId) -> Bdd {
        let v = self.var_of[u as usize];
        if v != NONE {
            return self.pos[v as usize];
        }
        let v = mgr.new_var();
        debug_assert_eq!(
            v as usize,
            self.update_of.len(),
            "manager and map out of step"
        );
        self.var_of[u as usize] = v;
        self.update_of.push(u);
        let lit = mgr.lit(v, true);
        self.pos.push(lit);
        lit
    }
}

/// Work counters of one task (or, summed, of a whole run).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskStats {
    /// Labels created by the IGP executor.
    pub labels: u64,
    /// Heap pushes by the IGP executor.
    pub heap_pushes: u64,
    /// Pushes skipped by the cost bounds (upper bound `hi` and corridor).
    pub pruned_pushes: u64,
    /// Cubes produced by cover extraction.
    pub cubes: u64,
    /// Of the cover extractions, cubes of relaxed violations (moved out of `cubes` by the
    /// caller that extracted them).
    pub relaxed_cubes: u64,
    /// Garbage collections after a finished property instance, to stay within the node budget.
    pub budget_collections: u64,
}

impl TaskStats {
    /// Adds `other` to `self`.
    pub fn add(&mut self, other: &TaskStats) {
        self.labels += other.labels;
        self.heap_pushes += other.heap_pushes;
        self.pruned_pushes += other.pruned_pushes;
        self.cubes += other.cubes;
        self.relaxed_cubes += other.relaxed_cubes;
        self.budget_collections += other.budget_collections;
    }
}

/// The cover of a violation has more cubes than allowed.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TooManyCubes {
    /// Number of cubes in the cover.
    pub cubes: usize,
    /// The limit.
    pub limit: usize,
}

/// One worker's symbolic context: BDD manager, variable map, counters and reusable buffers.
#[derive(Clone, Debug)]
pub struct Ctx {
    /// The BDD manager.
    pub mgr: Manager,
    /// Update variables of the current task.
    pub vars: VarMap,
    /// Counters of the current task.
    pub stats: TaskStats,
    /// Literals of all cubes of the violation being extracted.
    cube_lits: Vec<Lit>,
    /// `(start, end)` of each cube in `cube_lits`.
    cube_spans: Vec<(u32, u32)>,
}

impl Ctx {
    /// A context for a network with `num_updates` updates.
    pub fn new(num_updates: usize) -> Ctx {
        Ctx {
            mgr: Manager::new(),
            vars: VarMap::new(num_updates),
            stats: TaskStats::default(),
            cube_lits: Vec::new(),
            cube_spans: Vec::new(),
        }
    }

    /// Prepares for the next task: empties the manager, forgets the variables, zeroes the
    /// counters. Every handle from before becomes invalid.
    pub fn reset(&mut self) {
        self.mgr.reset();
        self.vars.reset();
        self.stats = TaskStats::default();
    }

    /// Mark-and-compact garbage collection of the manager ([`Manager::gc`]) that also keeps
    /// the literals this context caches. `roots` must call its argument once for every handle
    /// the caller still holds; it is called twice (mark, then rewrite in place). Every handle
    /// not visited becomes invalid.
    pub fn gc(&mut self, roots: &mut dyn FnMut(Visit<'_>)) {
        let pos = &mut self.vars.pos;
        self.mgr.gc(&mut |visit: Visit<'_>| {
            for b in pos.iter_mut() {
                visit(b);
            }
            roots(visit);
        });
    }

    /// `v_u` (positive) or `NOT v_u`, allocating the variable of `u` on first use.
    #[inline]
    pub fn lit(&mut self, u: UpdateId, positive: bool) -> Bdd {
        let p = self.vars.pos_lit(&mut self.mgr, u);
        if positive {
            p
        } else {
            !p
        }
    }

    /// The guard of a presence: `Always` is TRUE, `Before(u)` is `NOT v_u`, `After(u)` is `v_u`.
    #[inline]
    pub fn presence(&mut self, p: Presence) -> Bdd {
        match p {
            Presence::Always => Bdd::TRUE,
            Presence::Before(u) => self.lit(u, false),
            Presence::After(u) => self.lit(u, true),
        }
    }

    /// Translates a cube of manager literals into a clause over update ids, sorted (the kernel
    /// hands cubes out in an unspecified literal order).
    pub fn cube_to_clause(&self, cube: &[cursor_bdd::Lit], out: &mut Vec<Lit>) {
        out.clear();
        cube_into(&self.vars, cube, out);
        out[..].sort_unstable();
    }

    /// Extracts the prime cover of `viol` (Minato-Morreale `isop`) and appends one clause per
    /// cube to `db` with the given provenance (design.md, section 8, step 2). The clauses of
    /// this call are sorted, so their order does not depend on the kernel. Returns the number
    /// of cubes.
    ///
    /// Fails without touching `db` when the cover has more than `limit` cubes.
    pub fn emit_clauses(
        &mut self,
        viol: Bdd,
        provenance: u32,
        limit: usize,
        db: &mut ClauseDb,
    ) -> Result<usize, TooManyCubes> {
        let Ctx {
            mgr,
            vars,
            cube_lits,
            cube_spans,
            ..
        } = self;
        cube_lits.clear();
        cube_spans.clear();
        let mut count = 0usize;
        mgr.isop(viol, |cube| {
            count += 1;
            if count <= limit {
                let start = cube_lits.len();
                cube_into(vars, cube, cube_lits);
                cube_lits[start..].sort_unstable();
                cube_spans.push((start as u32, cube_lits.len() as u32));
            }
        });
        self.stats.cubes += count as u64;
        if count > limit {
            return Err(TooManyCubes {
                cubes: count,
                limit,
            });
        }
        let lits = &self.cube_lits;
        self.cube_spans.sort_unstable_by(|a, b| {
            let ca = &lits[a.0 as usize..a.1 as usize];
            let cb = &lits[b.0 as usize..b.1 as usize];
            ca.len().cmp(&cb.len()).then_with(|| ca.cmp(cb))
        });
        for &(s, e) in &self.cube_spans {
            db.push(&self.cube_lits[s as usize..e as usize], provenance);
        }
        Ok(count)
    }
}

/// Appends the clause literals of `cube` to `out`, unsorted.
fn cube_into(vars: &VarMap, cube: &[cursor_bdd::Lit], out: &mut Vec<Lit>) {
    out.extend(cube.iter().map(|l| {
        let u = vars
            .update_of(l.var)
            .expect("cube variable not allocated through the variable map");
        Lit::new(u, l.positive)
    }));
}

/// A guarded value: a set of `(value, guard)` entries with distinct values and pairwise
/// disjoint, non-FALSE guards. In the states of an entry's guard the value is that entry's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sym<V> {
    entries: SmallVec<[(V, Bdd); 2]>,
}

impl<V: Copy + Eq> Default for Sym<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V: Copy + Eq> Sym<V> {
    /// No entry (defined in no state).
    pub fn new() -> Self {
        Sym {
            entries: SmallVec::new(),
        }
    }

    /// Removes every entry, keeping the allocation.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// True if there is no entry.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The entries, in insertion order of their values.
    pub fn entries(&self) -> &[(V, Bdd)] {
        &self.entries
    }

    /// ORs `g` into the entry of `v` (creating it). The caller keeps guards of different values
    /// disjoint. A FALSE guard is ignored.
    pub fn add(&mut self, mgr: &mut Manager, v: V, g: Bdd) {
        if g.is_false() {
            return;
        }
        if let Some(e) = self.entries.iter_mut().find(|e| e.0 == v) {
            e.1 = mgr.or(e.1, g);
        } else {
            self.entries.push((v, g));
        }
    }

    /// The guard of `v`, FALSE if absent.
    pub fn guard_of(&self, v: V) -> Bdd {
        self.entries
            .iter()
            .find(|e| e.0 == v)
            .map_or(Bdd::FALSE, |e| e.1)
    }

    /// The OR of all guards: the states in which some value is defined.
    pub fn domain(&self, mgr: &mut Manager) -> Bdd {
        let mut d = Bdd::FALSE;
        for &(_, g) in &self.entries {
            d = mgr.or(d, g);
        }
        d
    }
}

/// A candidate for [`sweep`]: smaller keys are preferred.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Cand<K, V> {
    /// Preference key; must be a total order including the tie-break.
    pub key: K,
    /// The value selected when this candidate wins.
    pub val: V,
    /// States in which the candidate is available.
    pub guard: Bdd,
}

/// Guarded selection of the best candidate: MergeRoute (Alg. 2) and `f_sel` (Eq. 6).
///
/// Sorts `cands` by key and walks them once; each candidate wins in the states where it is
/// available and no better candidate is (`guard AND NOT taken`). `out` is cleared and receives
/// the winners. Returns `taken`, the states in which some candidate is available. A single
/// candidate, or a best candidate whose guard is TRUE, needs no BDD operation.
///
/// Keys should be distinct; candidates with equal keys are taken in the order the (unstable,
/// but deterministic) sort leaves them.
pub fn sweep<K: Ord, V: Copy + Eq>(
    mgr: &mut Manager,
    cands: &mut [Cand<K, V>],
    out: &mut Sym<V>,
) -> Bdd {
    out.clear();
    cands.sort_unstable_by(|a, b| a.key.cmp(&b.key));
    let mut taken = Bdd::FALSE;
    for c in cands.iter() {
        let g = if taken.is_false() {
            c.guard
        } else {
            mgr.and_not(c.guard, taken)
        };
        if g.is_false() {
            continue;
        }
        out.add(mgr, c.val, g);
        taken = if taken.is_false() {
            g
        } else {
            mgr.or(taken, g)
        };
        if taken.is_true() {
            break;
        }
    }
    taken
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varmap_allocates_on_first_use_and_resets() {
        let mut ctx = Ctx::new(10);
        let a = ctx.lit(7, true);
        let b = ctx.lit(3, false);
        assert_eq!(ctx.lit(7, true), a);
        assert_eq!(ctx.lit(3, true), !b);
        assert_eq!(ctx.vars.num_vars(), 2);
        assert_eq!(ctx.vars.update_of(0), Some(7));
        assert_eq!(ctx.vars.var_of(3), Some(1));
        assert!(ctx.mgr.eval(a, |v| v == 0));
        assert!(!ctx.mgr.eval(b, |v| v == 1));
        ctx.reset();
        assert_eq!(ctx.vars.num_vars(), 0);
        assert_eq!(ctx.vars.var_of(7), None);
        let c = ctx.lit(3, true);
        assert_eq!(ctx.vars.var_of(3), Some(0));
        assert!(ctx.mgr.eval(c, |v| v == 0));
    }

    #[test]
    fn presence_guards() {
        let mut ctx = Ctx::new(2);
        assert!(ctx.presence(Presence::Always).is_true());
        let b = ctx.presence(Presence::Before(1));
        let a = ctx.presence(Presence::After(1));
        assert_eq!(b, !a);
        assert_eq!(a, ctx.lit(1, true));
    }

    #[test]
    fn emit_clauses_sorted_and_limited() {
        let mut ctx = Ctx::new(4);
        // (u0 AND NOT u2) OR (u3 AND NOT u1)
        let a = ctx.lit(2, false);
        let b = ctx.lit(0, true);
        let c = ctx.lit(3, true);
        let d = ctx.lit(1, false);
        let x = ctx.mgr.and(a, b);
        let y = ctx.mgr.and(c, d);
        let f = ctx.mgr.or(x, y);
        let mut db = ClauseDb::new();
        assert_eq!(ctx.emit_clauses(f, 9, 10, &mut db), Ok(2));
        assert_eq!(db.len(), 2);
        assert_eq!(db.clause(0), &[Lit::pos(0), Lit::neg(2)]);
        assert_eq!(db.clause(1), &[Lit::neg(1), Lit::pos(3)]);
        assert_eq!(db.provenance(1), 9);
        let mut db2 = ClauseDb::new();
        assert_eq!(
            ctx.emit_clauses(f, 9, 1, &mut db2),
            Err(TooManyCubes { cubes: 2, limit: 1 })
        );
        assert!(db2.is_empty());
    }

    #[test]
    fn sweep_selects_best_per_state() {
        let mut ctx = Ctx::new(3);
        let u0 = ctx.lit(0, true);
        let u1 = ctx.lit(1, true);
        let mut cands = [
            Cand {
                key: 3,
                val: 'c',
                guard: Bdd::TRUE,
            },
            Cand {
                key: 1,
                val: 'a',
                guard: u0,
            },
            Cand {
                key: 2,
                val: 'b',
                guard: u1,
            },
        ];
        let mut out = Sym::new();
        let taken = sweep(&mut ctx.mgr, &mut cands, &mut out);
        assert!(taken.is_true());
        assert_eq!(out.guard_of('a'), u0);
        let b = ctx.mgr.and_not(u1, u0);
        assert_eq!(out.guard_of('b'), b);
        let ab = ctx.mgr.or(u0, u1);
        assert_eq!(out.guard_of('c'), !ab);
        assert_eq!(out.domain(&mut ctx.mgr), Bdd::TRUE);
        assert_eq!(out.guard_of('z'), Bdd::FALSE);
    }

    #[test]
    fn sweep_true_best_needs_no_operation() {
        let mut ctx = Ctx::new(1);
        let u0 = ctx.lit(0, true);
        let before = ctx.mgr.stats().cache_lookups;
        let mut cands = [
            Cand {
                key: 2,
                val: 1u8,
                guard: u0,
            },
            Cand {
                key: 1,
                val: 0u8,
                guard: Bdd::TRUE,
            },
        ];
        let mut out = Sym::new();
        assert!(sweep(&mut ctx.mgr, &mut cands, &mut out).is_true());
        assert_eq!(out.entries(), &[(0u8, Bdd::TRUE)]);
        assert_eq!(ctx.mgr.stats().cache_lookups, before);
    }
}
