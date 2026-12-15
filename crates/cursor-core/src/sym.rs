//! Per-worker symbolic context and guarded values (design.md, section 6).
//!
//! A [`Ctx`] owns the BDD manager of one worker thread and the map between update ids and the
//! manager's local variables. It is reset between tasks, so every task starts with an empty
//! manager and allocates variables only for the updates it meets (or, in an IGP run with
//! targets and the boundary order, for the updates the run predicts it will meet; see
//! [`crate::igp::VarOrder`]).
//! A second manager serves cover extraction only ([`Ctx::emit_clauses`]), so that the garbage
//! of an extraction never enters the main manager. A violation of at most six variables, the
//! common case on BGP inputs, needs neither: its cover is computed on truth tables
//! ([`Manager::isop_small`]).
//!
//! A variable goes on top of the order when it is allocated, so the sequence of first `lit`
//! calls fixes the order. Nothing here depends on which variable is closer to the root. Cubes
//! from `isop` are sorted before they leave this module, and the clauses of one violation are
//! sorted too, so the output depends only on the cover. With [`CoverOrder::Weight`] the cover
//! of a large violation is extracted in another variable order (design.md, section 8,
//! "Variable order of the extraction"); it is then another irredundant prime cover of the
//! same function.

use std::time::{Duration, Instant};

use cursor_bdd::{Bdd, CoverStop, Manager, OrderScratch, Var, Visit, ISOP_SMALL_VARS};
use cursor_model::{Presence, UpdateId};
use cursor_rules::{ClauseDb, Lit};
use serde::Serialize;
use smallvec::SmallVec;

/// Violations with fewer nodes than this (terminal included) are extracted in the run's
/// variable order without computing another. On generated inputs (design.md, section 8) the
/// extraction of such violations takes milliseconds in any order, and a rebuild would cost
/// about as much as it can save.
pub const COVER_REORDER_MIN_NODES: usize = 1024;
/// The rebuild in the weight order gives up when the cover manager holds more than this many
/// times the nodes of the violation (or reaches its hard node limit). The rebuild is used only
/// if the result is at most [`COVER_REORDER_RATIO`] times the violation, so a rebuild this far
/// past that bound is wasted work; the factor leaves room for the intermediate nodes the
/// rebuild creates and collects afterwards.
pub const COVER_REORDER_FACTOR: usize = 64;
/// The function rebuilt in the weight order is used for the extraction only if it has at most
/// this many times the nodes of the violation. Measured on generated IGP inputs: wherever the
/// weight order made the extraction faster the rebuilt function had at most 1.15 times the
/// nodes of the violation, wherever it made it slower more than twice as many (design.md,
/// section 8, has the numbers).
pub const COVER_REORDER_RATIO: f64 = 1.5;

/// Variable order in which [`Ctx::emit_clauses`] extracts a cover.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CoverOrder {
    /// The order of the task's manager, always: the cubes are those `isop` gives there.
    Same,
    /// For a violation of at least [`COVER_REORDER_MIN_NODES`] nodes, the order of decreasing
    /// variable weight ([`Manager::var_weights`]), when the violation rebuilt in it is small
    /// enough ([`COVER_REORDER_RATIO`]); otherwise as `Same`. The cover is then another
    /// irredundant prime cover of the same function.
    #[default]
    Weight,
}

/// What the last [`Ctx::emit_clauses`] did about the variable order.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CoverReport {
    /// Nodes of the violation, terminal included (0 when it was not counted: with
    /// [`CoverOrder::Same`] for a violation of more than six variables).
    pub nodes: usize,
    /// The cover was computed on truth tables ([`Manager::isop_small`], a violation of at most
    /// six variables); the cover manager was not used.
    pub small: bool,
    /// The violation was rebuilt in the weight order (it was large enough and not in that
    /// order already).
    pub rebuilt: bool,
    /// Nodes of the rebuilt function, terminal included; `None` if the rebuild gave up.
    pub rebuilt_nodes: Option<usize>,
    /// The reported result is that of the extraction in the weight order.
    pub used: bool,
    /// Time spent on the weights, the rebuild and its collection (not on extractions).
    pub rebuild_time: Duration,
}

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
    /// Garbage collections of the cover manager during cover extraction.
    pub cover_collections: u64,
    /// Runs of the IGP executor made by IGP tasks, rounds of the refinement included.
    pub igp_rounds: u64,
    /// Violations rebuilt in the weight order for their extraction ([`CoverOrder::Weight`]).
    pub cover_rebuilds: u64,
    /// Of those, the ones whose result came from the extraction in the weight order (the
    /// others were too large, or their extraction ran out of nodes and the run's order was
    /// used).
    pub cover_rebuilds_used: u64,
    /// Violations whose cover was computed on truth tables ([`Ctx::set_small_covers`]).
    pub small_covers: u64,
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
        self.cover_collections += other.cover_collections;
        self.igp_rounds += other.igp_rounds;
        self.cover_rebuilds += other.cover_rebuilds;
        self.cover_rebuilds_used += other.cover_rebuilds_used;
        self.small_covers += other.small_covers;
    }
}

/// Why [`Ctx::emit_clauses`] produced no clause.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CoverError {
    /// The cover has more cubes than allowed. The extraction stops at the first cube over the
    /// limit, so `cubes` is `limit + 1`.
    TooManyCubes {
        /// Cubes seen when the extraction stopped.
        cubes: usize,
        /// The limit.
        limit: usize,
    },
    /// The extraction needs more BDD nodes than the node budget allows (or the main manager
    /// had already overflowed its limit, so the violation was meaningless).
    TooManyNodes {
        /// The node budget ([`Ctx::node_budget`]).
        limit: usize,
    },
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
    /// The manager of cover extraction: reset, filled with one violation and emptied by the
    /// bounded extraction in every [`Ctx::emit_clauses`]. Same variable numbering as `mgr`.
    cover: Manager,
    /// The node budget ([`Ctx::set_node_budget`]).
    max_nodes: usize,
    /// Literals of all cubes of the violation being extracted.
    cube_lits: Vec<Lit>,
    /// `(start, end)` of each cube in `cube_lits`.
    cube_spans: Vec<(u32, u32)>,
    /// The variable order of cover extraction ([`Ctx::set_cover_order`]).
    cover_order: CoverOrder,
    /// Covers of small violations on truth tables ([`Ctx::set_small_covers`]).
    small_covers: bool,
    /// Buffers of the weights and of the rebuild.
    order_scratch: OrderScratch,
    /// `(variable, weight)` of the support of the violation, ascending by variable.
    weights: Vec<(Var, f64)>,
    /// Indices into `weights`, sorted lightest first.
    ranked: Vec<u32>,
    /// Per variable of `mgr`: its variable in the cover manager.
    var_map: Vec<Var>,
    /// Per variable of the cover manager after a rebuild: its update.
    cover_update: Vec<UpdateId>,
    /// What the last extraction did about the order.
    last_cover: CoverReport,
}

impl Ctx {
    /// A context for a network with `num_updates` updates.
    pub fn new(num_updates: usize) -> Ctx {
        Ctx {
            mgr: Manager::new(),
            vars: VarMap::new(num_updates),
            stats: TaskStats::default(),
            cover: Manager::new(),
            max_nodes: usize::MAX,
            cube_lits: Vec::new(),
            cube_spans: Vec::new(),
            cover_order: CoverOrder::default(),
            small_covers: true,
            order_scratch: OrderScratch::new(),
            weights: Vec::new(),
            ranked: Vec::new(),
            var_map: Vec::new(),
            cover_update: Vec::new(),
            last_cover: CoverReport::default(),
        }
    }

    /// Sets the variable order of cover extraction ([`CoverOrder`], default `Weight`). Kept
    /// by [`Ctx::reset`].
    pub fn set_cover_order(&mut self, order: CoverOrder) {
        self.cover_order = order;
    }

    /// The variable order of cover extraction.
    pub fn cover_order(&self) -> CoverOrder {
        self.cover_order
    }

    /// Computes the cover of a violation of at most six variables on truth tables
    /// ([`Manager::isop_small`]) instead of in the cover manager (default on). The cubes are
    /// the same either way, under either [`CoverOrder`]; only the time differs. Kept by
    /// [`Ctx::reset`].
    pub fn set_small_covers(&mut self, on: bool) {
        self.small_covers = on;
    }

    /// Whether covers of small violations are computed on truth tables.
    pub fn small_covers(&self) -> bool {
        self.small_covers
    }

    /// What the last [`Ctx::emit_clauses`] did about the variable order.
    pub fn last_cover(&self) -> CoverReport {
        self.last_cover
    }

    /// Sets the node budget: live nodes of a task at most `max_nodes` (checked by the callers
    /// that can collect), and a hard limit of `2 * max_nodes` (saturating) on both managers
    /// ([`Manager::set_node_limit`]), so that no phase can grow a manager past twice the budget.
    /// A main manager that reaches the limit is in the overflow state
    /// ([`Manager::overflowed`]) until the next [`Ctx::reset`]; callers must check it before a
    /// result leaves the manager. The default is no budget and no limit.
    pub fn set_node_budget(&mut self, max_nodes: usize) {
        self.max_nodes = max_nodes;
        let hard = Some(max_nodes.saturating_mul(2));
        self.mgr.set_node_limit(hard);
        self.cover.set_node_limit(hard);
    }

    /// The node budget set by [`Ctx::set_node_budget`] (`usize::MAX` if none).
    pub fn node_budget(&self) -> usize {
        self.max_nodes
    }

    /// Nodes the cover manager holds (after a failed extraction: when it stopped).
    pub fn cover_nodes(&self) -> usize {
        self.cover.num_nodes()
    }

    /// Work counters of the cover manager since this context was created.
    pub fn cover_stats(&self) -> cursor_bdd::Stats {
        self.cover.stats()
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

    /// Extracts an irredundant prime cover of `viol` (Minato-Morreale `isop`) and appends one
    /// clause per cube to `db` with the given provenance (design.md, section 8, step 2). The
    /// clauses of this call are sorted, so their order does not depend on the kernel. Returns
    /// the number of cubes.
    ///
    /// A violation of at most [`ISOP_SMALL_VARS`] variables gets the cover `mgr.isop(viol)`
    /// would emit, computed on truth tables by [`Manager::isop_small`] without creating a node
    /// (unless switched off with [`Ctx::set_small_covers`]); the cover manager is not used, and
    /// the node budget cannot be exceeded. Every other extraction runs in the context's cover
    /// manager, not in `mgr`: `viol` is imported into it after [`Manager::reset_to_new`]
    /// ([`Manager::import_with`]), and [`Manager::isop_bounded`] collects garbage there as it
    /// goes, with the node budget as its bound. With [`CoverOrder::Same`] the cubes are
    /// those `mgr.isop(viol)` would emit. With [`CoverOrder::Weight`] (the default) a violation
    /// of at least [`COVER_REORDER_MIN_NODES`] nodes is rebuilt in the cover manager in the
    /// order of decreasing variable weight ([`Manager::var_weights`], ties in the run's order)
    /// with [`Manager::import_ordered`], unless it is in that order already; if the rebuild
    /// stays within [`COVER_REORDER_FACTOR`] times the violation while it runs and ends with
    /// at most [`COVER_REORDER_RATIO`] times its nodes, the cover is extracted there. Otherwise,
    /// and when that extraction runs out of nodes, the cover is extracted in the run's order as
    /// with `Same`, so nothing fails for nodes that succeeds with `Same`. `mgr` is not
    /// modified, and no handle of it is invalidated.
    ///
    /// Fails without touching `db` when the cover has more than `limit` cubes (stopping at the
    /// first cube over the limit), when the extraction needs more nodes than the budget, or when
    /// `mgr` has overflowed its node limit. `stats.cubes` counts the cubes of the extraction
    /// whose result is reported.
    pub fn emit_clauses(
        &mut self,
        viol: Bdd,
        provenance: u32,
        limit: usize,
        db: &mut ClauseDb,
    ) -> Result<usize, CoverError> {
        if self.mgr.overflowed() {
            return Err(CoverError::TooManyNodes {
                limit: self.max_nodes,
            });
        }
        self.last_cover = CoverReport::default();
        let small = if self.small_covers {
            self.extract_small(viol, limit)
        } else {
            None
        };
        let r = match small {
            Some(r) => r,
            None => match self.extract_reordered(viol, limit) {
                Some(r) => r,
                None => {
                    // A fresh state, so that the extraction does not depend on earlier ones.
                    self.cover.reset_to_new();
                    let f = self
                        .cover
                        .import_with(&self.mgr, viol, &mut self.order_scratch);
                    self.extract(f, limit, false)
                }
            },
        };
        let count = match r {
            Ok(count) => count,
            Err(CoverStop::TooManyCubes) => {
                self.stats.cubes += (limit as u64).saturating_add(1);
                return Err(CoverError::TooManyCubes {
                    cubes: limit.saturating_add(1),
                    limit,
                });
            }
            Err(CoverStop::TooManyNodes) => {
                self.stats.cubes += self.cube_spans.len() as u64;
                return Err(CoverError::TooManyNodes {
                    limit: self.max_nodes,
                });
            }
        };
        self.stats.cubes += count as u64;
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

    /// The cover of `viol` on truth tables into `cube_lits` and `cube_spans` (cleared first),
    /// if it depends on at most [`ISOP_SMALL_VARS`] variables; `None` otherwise. The cubes
    /// past `limit` are counted but not kept, and a count over `limit` is `TooManyCubes`.
    fn extract_small(&mut self, viol: Bdd, limit: usize) -> Option<Result<usize, CoverStop>> {
        let Ctx {
            mgr,
            vars,
            cube_lits,
            cube_spans,
            ..
        } = self;
        cube_lits.clear();
        cube_spans.clear();
        let (count, nodes) = mgr.isop_small(viol, |cube| {
            debug_assert!(cube.len() <= ISOP_SMALL_VARS);
            if cube_spans.len() >= limit {
                return;
            }
            let start = cube_lits.len();
            cube_into(vars, cube, cube_lits);
            cube_lits[start..].sort_unstable();
            cube_spans.push((start as u32, cube_lits.len() as u32));
        })?;
        self.last_cover.small = true;
        self.last_cover.nodes = nodes;
        self.stats.small_covers += 1;
        Some(if count > limit {
            Err(CoverStop::TooManyCubes)
        } else {
            Ok(count)
        })
    }

    /// The extraction in the weight order, if [`Ctx::emit_clauses`] uses it for `viol`: `None`
    /// when the run's order is to be used (with the cover manager in any state).
    fn extract_reordered(&mut self, viol: Bdd, limit: usize) -> Option<Result<usize, CoverStop>> {
        if self.cover_order != CoverOrder::Weight {
            return None;
        }
        let start = Instant::now();
        // The weights only for violations large enough to be reordered.
        let small =
            self.mgr
                .node_count_capped(viol, COVER_REORDER_MIN_NODES, &mut self.order_scratch);
        if small < COVER_REORDER_MIN_NODES {
            self.last_cover.nodes = small;
            return None;
        }
        let n = self
            .mgr
            .var_weights(viol, &mut self.order_scratch, &mut self.weights);
        self.last_cover.nodes = n;
        // Lightest at the bottom, heaviest on top; equal weights keep their relative order.
        let w = &self.weights;
        self.ranked.clear();
        self.ranked.extend(0..w.len() as u32);
        self.ranked.sort_unstable_by(|&a, &b| {
            let (a, b) = (w[a as usize], w[b as usize]);
            a.1.total_cmp(&b.1).then(a.0.cmp(&b.0))
        });
        if self
            .ranked
            .iter()
            .enumerate()
            .all(|(k, &i)| k == i as usize)
        {
            // The run's order already.
            return None;
        }
        self.last_cover.rebuilt = true;
        self.stats.cover_rebuilds += 1;
        let top = w.last().map_or(0, |&(x, _)| x as usize + 1);
        self.var_map.clear();
        self.var_map.resize(top, Var::MAX);
        self.cover_update.clear();
        for (k, &i) in self.ranked.iter().enumerate() {
            let x = w[i as usize].0;
            self.var_map[x as usize] = k as Var;
            self.cover_update.push(
                self.vars
                    .update_of(x)
                    .expect("violation variable not allocated through the variable map"),
            );
        }
        self.cover.reset_to_new();
        let hard = self.cover.node_limit().unwrap_or(usize::MAX);
        let max = COVER_REORDER_FACTOR.saturating_mul(n).min(hard);
        let rebuilt =
            self.cover
                .import_ordered(&self.mgr, viol, &self.var_map, max, &mut self.order_scratch);
        let Some(mut f) = rebuilt else {
            self.last_cover.rebuild_time = start.elapsed();
            return None;
        };
        self.cover.gc(&mut |visit: Visit<'_>| visit(&mut f));
        let size = self.cover.num_nodes();
        self.last_cover.rebuilt_nodes = Some(size);
        self.last_cover.rebuild_time = start.elapsed();
        if size as f64 > COVER_REORDER_RATIO * n as f64 {
            return None;
        }
        let r = self.extract(f, limit, true);
        if r == Err(CoverStop::TooManyNodes) {
            return None;
        }
        self.last_cover.used = true;
        self.stats.cover_rebuilds_used += 1;
        Some(r)
    }

    /// Bounded extraction of `f`, a function of the cover manager, into `cube_lits` and
    /// `cube_spans` (cleared first); `reordered`: the cover manager's variables are those of a
    /// rebuild (`cover_update`), otherwise those of `mgr` (`vars`).
    fn extract(&mut self, f: Bdd, limit: usize, reordered: bool) -> Result<usize, CoverStop> {
        let Ctx {
            vars,
            cover,
            cube_lits,
            cube_spans,
            cover_update,
            max_nodes,
            ..
        } = self;
        cube_lits.clear();
        cube_spans.clear();
        let gcs = cover.stats().gcs;
        let r = cover.isop_bounded(f, limit, *max_nodes, |cube| {
            let start = cube_lits.len();
            if reordered {
                cube_lits.extend(
                    cube.iter()
                        .map(|l| Lit::new(cover_update[l.var as usize], l.positive)),
                );
            } else {
                cube_into(vars, cube, cube_lits);
            }
            cube_lits[start..].sort_unstable();
            cube_spans.push((start as u32, cube_lits.len() as u32));
        });
        self.stats.cover_collections += self.cover.stats().gcs - gcs;
        r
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
            Err(CoverError::TooManyCubes { cubes: 2, limit: 1 })
        );
        assert!(db2.is_empty());
        // The main manager is not touched; its handles stay valid.
        let nodes = ctx.mgr.num_nodes();
        assert_eq!(ctx.emit_clauses(f, 9, 10, &mut db2), Ok(2));
        assert_eq!(ctx.mgr.num_nodes(), nodes);
        assert_eq!(ctx.mgr.or(x, y), f);
    }

    #[test]
    fn emit_clauses_small_covers() {
        // Functions over 1 to 9 of 12 updates, from random truth tables; the variables are
        // allocated in a scrambled order so that update ids and variables differ.
        let mut ctx = Ctx::new(12);
        for u in [7, 2, 11, 0, 5, 9, 1, 4, 10, 3, 8, 6] {
            ctx.lit(u, true);
        }
        let mut seed = 0x1234_5678_9ABC_DEF0u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (mut small, mut large) = (0, 0);
        for round in 0..400 {
            let k = 1 + round % 9;
            let mut f = Bdd::FALSE;
            for _ in 0..1 + next() % 6 {
                let mut cube = Bdd::TRUE;
                for u in 0..k as u32 {
                    let l = match next() % 3 {
                        0 => continue,
                        1 => ctx.lit(u, true),
                        _ => ctx.lit(u, false),
                    };
                    cube = ctx.mgr.and(cube, l);
                }
                f = ctx.mgr.or(f, cube);
            }
            let vars = ctx.mgr.support(f).len();
            for order in [CoverOrder::Same, CoverOrder::Weight] {
                ctx.set_cover_order(order);
                ctx.set_small_covers(false);
                let mut off = ClauseDb::new();
                let k_off = ctx.emit_clauses(f, 3, usize::MAX, &mut off).unwrap();
                ctx.set_small_covers(true);
                let before = (ctx.stats, ctx.cover_stats());
                let mut on = ClauseDb::new();
                let k_on = ctx.emit_clauses(f, 3, usize::MAX, &mut on).unwrap();
                assert_eq!((k_on, &on), (k_off, &off), "{order:?}, {vars} variables");
                let rep = ctx.last_cover();
                assert_eq!(rep.small, vars <= 6);
                assert_eq!(
                    ctx.stats.small_covers - before.0.small_covers,
                    u64::from(vars <= 6)
                );
                assert_eq!(ctx.stats.cubes - before.0.cubes, k_on as u64);
                if vars <= 6 {
                    assert_eq!(rep.nodes, ctx.mgr.node_count(f));
                    assert_eq!(ctx.cover_stats(), before.1, "the cover manager is not used");
                    small += 1;
                } else {
                    large += 1;
                }
                // One cube fewer than the cover: the cube error, as without small covers.
                if k_on > 0 {
                    let cubes = ctx.stats.cubes;
                    let mut db = ClauseDb::new();
                    assert_eq!(
                        ctx.emit_clauses(f, 3, k_on - 1, &mut db),
                        Err(CoverError::TooManyCubes {
                            cubes: k_on,
                            limit: k_on - 1
                        })
                    );
                    assert!(db.is_empty());
                    assert_eq!(ctx.stats.cubes - cubes, k_on as u64);
                }
            }
        }
        assert!(small > 200 && large > 100, "{small}, {large}");
    }

    #[test]
    fn emit_clauses_node_budget() {
        let mut ctx = Ctx::new(12);
        // Parity of 12 updates: 12 nodes, 2048 cubes.
        let mut f = Bdd::FALSE;
        for u in 0..12 {
            let l = ctx.lit(u, true);
            f = ctx.mgr.xor(f, l);
        }
        let mut db = ClauseDb::new();
        ctx.set_node_budget(8);
        assert_eq!(
            ctx.emit_clauses(f, 0, usize::MAX, &mut db),
            Err(CoverError::TooManyNodes { limit: 8 })
        );
        assert!(db.is_empty());
        ctx.set_node_budget(1 << 20);
        assert_eq!(ctx.emit_clauses(f, 0, usize::MAX, &mut db), Ok(2048));
        // An overflowed main manager is refused.
        ctx.set_node_budget(16);
        let g = ctx.mgr.and(f, !ctx.vars.pos[0]);
        let _ = ctx.mgr.or(g, f);
        let mut extra = Bdd::TRUE;
        for u in 0..12 {
            let l = ctx.lit(u, u % 2 == 0);
            extra = ctx.mgr.and(extra, l);
        }
        assert!(ctx.mgr.overflowed());
        let mut db2 = ClauseDb::new();
        assert_eq!(
            ctx.emit_clauses(f, 0, usize::MAX, &mut db2),
            Err(CoverError::TooManyNodes { limit: 16 })
        );
        ctx.reset();
        assert!(!ctx.mgr.overflowed());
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
