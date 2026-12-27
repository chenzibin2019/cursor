//! Slicing, the parallel run, merging and synthesis (design.md, section 10).
//!
//! 1. **Slice** the property instances into independent [`Task`]s from the model alone. Prefix
//!    destinations become BGP tasks (design.md, section 9); their route multiplexing graph is
//!    built once per call and shared read-only by all of them. In a network with eBGP sessions
//!    between its routers they become eBGP tasks instead, one per class of prefixes.
//! 2. **Run** the tasks on a rayon pool created for the call, one [`Ctx`] per worker, reset at
//!    the start of every task. Results are collected in task order.
//! 3. **Merge** the clauses into one database in instance order. [`synthesize`] then
//!    normalizes, layers the stringent rules and checks the sequence. When the stringent rules
//!    are cyclic it runs the exact search on the A-B rules (`cursor_rules::synthesize_ab`,
//!    [`Options::fallback`]), which finds an order or names rules that admit none.
//!
//! [`synthesize`] (with [`Options::skip_covered`]) runs step 2 lazily for waypoint instances
//! towards prefixes: an instance whose relaxed violation (without the IGP factor) is covered by
//! clauses of other instances needs no clause of its own, and only the instances that are not
//! covered are computed exactly, in a second round ([`analyze_for_synthesis`]).
//!
//! Nothing in [`Analysis`] or [`Output`] other than `stats` depends on timing or on the number
//! of threads: every task runs in a freshly reset context, so its BDDs (and the cubes extracted
//! from them) are the same whichever worker runs it.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use cursor_bdd::Bdd;
use cursor_model::{Network, Property, PropertyKind, RouterId, Target, UpdateId};
use cursor_rules::{
    check_sequence, sequence, synthesize_ab, synthesize_levels, AbError, AbOptions, AbSearch,
    AbStats, ClauseDb, Lit, SubsumptionIndex, SynthError,
};
use rayon::prelude::*;
use serde::Serialize;

use crate::bgp::{self, BgpEnv, BgpScratch, BgpSlice, BgpStats, Rmg};
use crate::blocks::{plan_igp_task, BlockCut, IgpPlan};
use crate::ebgp::{self, EbgpScratch, EbgpStats, Fabric};
use crate::fwd::{multipath_violation, waypoint_violation, FwdScratch};
use crate::igp::{self, connectivity, Connectivity, Graph, IgpOptions, IgpScratch, LabelDag};
use crate::sym::{CoverError, CoverOrder, Ctx, TaskStats};

/// Stack size of the pool's workers. BDD recursion depth is the number of variables on a path;
/// the stack is only reserved address space until it is touched.
const WORKER_STACK: usize = 256 << 20;

/// Options of [`analyze`] and [`synthesize`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Options {
    /// Worker threads; 0 means one per core. The fallback uses at most 8, on large rule sets
    /// ([`AbOptions::threads`]).
    pub threads: usize,
    /// Equal-cost multi-path forwarding; otherwise one next hop per state, the lowest link id
    /// (over eBGP sessions, the lowest router id).
    pub ecmp: bool,
    /// Largest number of cubes the cover of one property instance's violation may have.
    pub max_cubes_per_property: usize,
    /// Largest number of live BDD nodes one task may hold; no manager of a worker ever holds
    /// more than twice this (design.md, section 10, "The node budget").
    pub max_bdd_nodes: usize,
    /// [`synthesize`] skips the waypoint instances towards prefixes that other instances
    /// already cover ([`analyze_for_synthesis`]). [`analyze`] ignores it.
    pub skip_covered: bool,
    /// Reads a waypoint instance towards a prefix whose waypoint announces a route of the
    /// prefix's class (in any configuration) as "the source selects the waypoint as egress":
    /// its violation is the set of states in which the source selects a route through another
    /// egress ([`bgp::egress_waypoint`]); no label DAG is read. That set contains the default
    /// violation (some shortest path to the selected egress misses the waypoint), so an order
    /// safe under this reading is safe under the default one; but an instance can be violated
    /// at a corner under this reading only, and is then reported unsafe like any other.
    /// Other instances are unaffected, among them all of a network with eBGP sessions between
    /// its routers. Unlike `skip_covered` this changes what an instance means, so [`analyze`]
    /// honours it as well.
    pub egress_waypoints: bool,
    /// When the stringent rules are cyclic, [`synthesize`] searches exactly on the A-B rules
    /// (`cursor_rules::synthesize_ab`): it finds an order or proves that none exists
    /// ([`Error::NoSafeOrder`]). Off, a cycle is [`Error::NoStringentOrder`]. [`analyze`]
    /// ignores it.
    pub fallback: bool,
    /// Conflict budget of the CDCL solver in the exact search (the solver search, or a component
    /// that the learn search hands over); 0 means no limit. A count, not a time, so that the
    /// outcome does not depend on the machine ([`Error::SearchBudget`]).
    pub max_conflicts: u64,
    /// How the exact search goes on when the greedy order of a cyclic component is stuck: the
    /// learn search (the default), or the CDCL solver ([`AbSearch`]). Same verdicts either way.
    #[serde(serialize_with = "serialize_search")]
    pub fallback_search: AbSearch,
    /// With [`AbSearch::Learn`]: dead ends per component before the solver takes over; 0 means
    /// no limit. A count, like `max_conflicts`.
    pub max_dead_ends: u64,
    /// Order of the BDD variables in the IGP runs (connectivity, IGP and BGP tasks alike) and
    /// the eBGP runs ([`igp::VarOrder`]). `Boundary` applies to runs with targets; a run without
    /// targets allocates on first use under either value. The violations are the same functions
    /// under either order; time, node counts and the covers are not.
    pub igp_order: igp::VarOrder,
    /// Runs of IGP tasks refine the update set ([`igp::run_refined`], design.md, section 7,
    /// "Refinement of the update set"): each run gets variables only for the updates whose
    /// links lie on shortest paths from its targets. The violations are the same functions
    /// either way; time, node counts and the covers are not. Connectivity, BGP and eBGP tasks
    /// ignore it.
    pub igp_refine: bool,
    /// Variable order of cover extraction in every task ([`CoverOrder`], design.md, section
    /// 8, "Variable order of the extraction"). The rules describe the same states either way;
    /// with `Weight` a large violation can get another irredundant prime cover, so the number
    /// of rules can differ.
    pub cover_order: CoverOrder,
    /// Covers of violations of at most six variables are computed on truth tables
    /// ([`Ctx::set_small_covers`], design.md, section 6) instead of in the cover manager. The
    /// cubes are the same either way; only the time differs.
    pub small_covers: bool,
}

/// [`AbSearch`] by its variant name, as the derived enums of the options serialize
/// (`cursor-rules` has no serde dependency).
fn serialize_search<S: serde::Serializer>(search: &AbSearch, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(match search {
        AbSearch::Solver => "Solver",
        AbSearch::Learn => "Learn",
    })
}

impl Default for Options {
    fn default() -> Self {
        Options {
            threads: 0,
            ecmp: true,
            max_cubes_per_property: 100_000,
            max_bdd_nodes: 1 << 25,
            skip_covered: true,
            egress_waypoints: false,
            fallback: true,
            max_conflicts: 1_000_000,
            fallback_search: AbSearch::Learn,
            max_dead_ends: 1_000,
            igp_order: igp::VarOrder::Boundary,
            igp_refine: true,
            cover_order: CoverOrder::Weight,
            small_covers: true,
        }
    }
}

/// Which end of the update sequence violates a property.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub enum Corner {
    /// The initial configuration (no update applied).
    Initial,
    /// The target configuration (every update applied).
    Target,
}

/// A property instance violated in the initial or the target configuration. An instance
/// violated in both appears twice, once per corner.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct UnsafeInstance {
    /// Index into `Network::properties`.
    pub instance: usize,
    /// The violating corner.
    pub corner: Corner,
}

/// Work counters and wall time per phase. The only part of the results that may depend on
/// timing or on the number of threads.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Stats {
    /// Tasks run in the first round (static checks done while slicing do not count).
    pub tasks: usize,
    /// Tasks run in the second round of [`analyze_for_synthesis`]: one per BGP task with
    /// deferred instances that are not covered. Their work is included in the other counters.
    pub rerun_tasks: usize,
    /// Worker threads of the pool.
    pub threads: usize,
    /// Labels created by the IGP executor.
    pub labels: u64,
    /// Heap pushes of the IGP executor.
    pub heap_pushes: u64,
    /// Pushes skipped by the cost bounds.
    pub pruned_pushes: u64,
    /// BDD nodes created, over all workers, in their main and their cover managers.
    pub bdd_nodes_created: u64,
    /// Largest number of nodes one manager held at once: the maximum over every worker's main
    /// and cover manager.
    pub peak_nodes: usize,
    /// Largest number of nodes one cover manager held at once (included in `peak_nodes`).
    pub cover_peak_nodes: usize,
    /// BDD operation-cache lookups, main and cover managers.
    pub cache_lookups: u64,
    /// BDD operation-cache hits, main and cover managers.
    pub cache_hits: u64,
    /// Garbage collections of the cover managers during cover extraction.
    pub cover_collections: u64,
    /// Cubes extracted from violations.
    pub cubes: u64,
    /// Waypoint instances deferred in the first round of [`analyze_for_synthesis`].
    pub deferred_instances: usize,
    /// Of those, covered by the clauses of the instances computed exactly in the first round:
    /// they contribute no clause. The others are computed exactly in the second round.
    pub covered_instances: usize,
    /// Cubes of the relaxed violations of deferred instances (not in `cubes`).
    pub relaxed_cubes: u64,
    /// Waypoint instances towards prefixes read by egress ([`Options::egress_waypoints`]):
    /// computed in the first round without any label DAG, never deferred.
    pub egress_waypoint_instances: usize,
    /// Garbage collections after a finished instance of a connectivity, IGP or eBGP task, when
    /// the task was over the node budget.
    pub budget_collections: u64,
    /// Clauses before normalization.
    pub clauses_raw: usize,
    /// Clauses after normalization (0 for [`analyze`]).
    pub clauses: usize,
    /// Levels of the result (0 for [`analyze`]).
    pub levels: usize,
    /// BGP prefix classes propagated.
    pub bgp_classes: u64,
    /// Of those, in collapsed mode ("has a route" only).
    pub bgp_collapsed_classes: u64,
    /// Nodes of the route multiplexing graph (0 without prefix destinations).
    pub rmg_nodes: usize,
    /// Edges of the route multiplexing graph.
    pub rmg_edges: usize,
    /// RMG nodes visited, over all classes (only nodes that receive a route are visited).
    pub rmg_nodes_visited: u64,
    /// Route entries pushed along RMG edges, seeds included.
    pub bgp_pushes: u64,
    /// Candidates the BGP selection chose among, after merging equal entries.
    pub bgp_candidates: u64,
    /// BGP selections with at least two candidates.
    pub bgp_sweeps: u64,
    /// BGP tiers with several egress routers, decided by IGP cost.
    pub bgp_cost_tiers: u64,
    /// IGP runs triggered by the BGP executor (reachability and label DAGs); their labels and
    /// pushes are included in `labels` and `heap_pushes`.
    pub bgp_igp_runs: u64,
    /// Of those, label DAGs for properties, run with the instance sources as targets.
    pub bgp_targeted_runs: u64,
    /// Prefix classes routed by the eBGP executor.
    pub ebgp_classes: u64,
    /// Labels it created, one per router and AS-path length.
    pub ebgp_labels: u64,
    /// Routes announced to an eBGP neighbour that did not drop them.
    pub ebgp_announcements: u64,
    /// Runs of the IGP executor made by IGP tasks: one per planned run, plus the extra rounds
    /// of [`Options::igp_refine`].
    pub igp_rounds: u64,
    /// Violations rebuilt in the weight order for their cover extraction
    /// ([`Options::cover_order`]).
    pub cover_rebuilds: u64,
    /// Of those, the ones whose cover was extracted in the weight order.
    pub cover_rebuilds_used: u64,
    /// Violations whose cover was computed on truth tables, without the cover manager
    /// ([`Options::small_covers`]).
    pub small_covers: u64,
    /// Slicing.
    pub time_slice: Duration,
    /// Building and sorting the route multiplexing graph (part of `time_slice`).
    pub time_rmg: Duration,
    /// Running the tasks (the first round).
    pub time_run: Duration,
    /// Deciding which deferred instances are covered.
    pub time_cover: Duration,
    /// The second round.
    pub time_rerun: Duration,
    /// Merging the task results.
    pub time_merge: Duration,
    /// Normalization, levels, the exact search if it ran, and the sequence check.
    pub time_synth: Duration,
    /// Normalization (part of `time_synth`).
    pub time_normalize: Duration,
    /// Layering the stringent rules into levels, the attempt that fails on cyclic rules
    /// included (part of `time_synth`).
    pub time_levels: Duration,
    /// The sequence and its check against the clauses (part of `time_synth`).
    pub time_check: Duration,
    /// The exact search on the A-B rules, when the stringent rules were cyclic and it found
    /// the order. Not serialized when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<FallbackStats>,
}

/// Counters of the exact search on the A-B rules (design.md, section 5), from the input to what
/// the solver saw, and its time. Everything but `time` is deterministic.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct FallbackStats {
    /// Updates that occur in some rule.
    pub rule_updates: u64,
    /// Decomposition passes: the deepest nesting of components that had to be decomposed again.
    pub passes: u32,
    /// Irreducible cyclic components left by the decomposition.
    pub components: u32,
    /// Updates in those components, summed.
    pub component_updates: u64,
    /// Rules in those components, summed.
    pub component_rules: u64,
    /// Updates of the largest component (by rules).
    pub largest_updates: u64,
    /// Rules of the largest component.
    pub largest_rules: u64,
    /// Components settled by the greedy order.
    pub greedy_components: u32,
    /// Components on which the solver ran.
    pub solver_components: u32,
    /// Solver runs, summed over those components (one per lazy round).
    pub solver_rounds: u64,
    /// Rules handed to the solver, each counted once per component, summed.
    pub solver_rules: u64,
    /// Distinct updates of those rules, summed over components.
    pub solver_updates: u64,
    /// Solver decisions.
    pub decisions: u64,
    /// Literals propagated by the solver.
    pub propagations: u64,
    /// Solver conflicts, Boolean and theory.
    pub conflicts: u64,
    /// Conflicts found by the acyclicity theory.
    pub theory_conflicts: u64,
    /// Solver restarts.
    pub restarts: u64,
    /// Learnt clauses.
    pub learnt_clauses: u64,
    /// Learnt clauses removed again.
    pub deleted_clauses: u64,
    /// Dependency graphs on all updates explored before the order, or before the proof that
    /// there is none: the stringent graph, the decomposed graph when the decomposition settled
    /// a rule (`decomposed`), and the candidate orders tried after it (`candidates`).
    pub graphs: u64,
    /// 1 when the decomposition settled a rule (the decomposed graph differs from the
    /// stringent one), else 0.
    pub decomposed: u32,
    /// Candidate orders of all updates tried after the decomposition: the first one when a
    /// cyclic component is left; under the learn search one per dead end that is neither the
    /// proof nor the last one allowed, one per full order that breaks a rule not active yet,
    /// and the first order of the mirrored direction; and one per solver round that returns an
    /// order.
    pub candidates: u64,
    /// The learn search's counters, when it ran ([`Options::fallback_search`]). Not serialized
    /// when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub learn: Option<LearnStats>,
    /// Wall time of the search, shrinking a conflicting subset included.
    pub time: Duration,
}

/// Counters of the learn search ([`AbSearch::Learn`], design.md, section 5).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct LearnStats {
    /// Components settled by learning after at least one dead end, without the solver.
    pub learn_components: u32,
    /// Dead ends of the greedy order, summed over components.
    pub dead_ends: u64,
    /// Rules learnt at those dead ends.
    pub learnt_rules: u64,
    /// Updates in the `one_of` sides (the knots) of the learnt rules, summed.
    pub learnt_a_updates: u64,
    /// Updates in the `before_last_of` sides of the learnt rules, summed.
    pub learnt_b_updates: u64,
    /// Original rules behind a proof of no order, before shrinking.
    pub proof_rules: u64,
    /// Components handed to the solver when the dead-end budget ran out.
    pub handoffs: u32,
    /// Full orders that broke a rule not active yet, summed over components (each one more
    /// candidate).
    pub learn_rounds: u64,
    /// Rules that those orders broke, which the search then made active.
    pub activated_rules: u64,
    /// Components on which the search also ran its mirrored direction (from the last update
    /// back), after 64 dead ends, or one per 4,096 literals of the component's rules when that
    /// is more.
    pub mirrored: u32,
}

impl FallbackStats {
    fn new(s: &AbStats, time: Duration, search: AbSearch) -> FallbackStats {
        FallbackStats {
            rule_updates: s.rule_updates,
            passes: s.rounds,
            components: s.components,
            component_updates: s.component_updates,
            component_rules: s.component_clauses,
            largest_updates: s.largest_updates,
            largest_rules: s.largest_clauses,
            greedy_components: s.initial_order_valid,
            solver_components: s.solver_components,
            solver_rounds: s.solver_rounds,
            solver_rules: s.solver_rules,
            solver_updates: s.solver_updates,
            decisions: s.decisions,
            propagations: s.propagations,
            conflicts: s.conflicts,
            theory_conflicts: s.theory_conflicts,
            restarts: s.restarts,
            learnt_clauses: s.learnt_clauses,
            deleted_clauses: s.deleted_clauses,
            graphs: s.graphs(),
            decomposed: u32::from(s.settled_rules > 0),
            candidates: s.candidates,
            learn: (search == AbSearch::Learn).then_some(LearnStats {
                learn_components: s.learn_components,
                dead_ends: s.dead_ends,
                learnt_rules: s.learnt_rules,
                learnt_a_updates: s.learnt_a_updates,
                learnt_b_updates: s.learnt_b_updates,
                proof_rules: s.proof_rules,
                handoffs: s.handoffs,
                learn_rounds: s.learn_rounds,
                activated_rules: s.activated_rules,
                mirrored: s.mirrored,
            }),
            time,
        }
    }
}

/// The result of [`analyze`] and [`analyze_for_synthesis`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Analysis {
    /// Raw clauses in instance order; the provenance is the index into `Network::properties`.
    /// Inside one instance clauses are sorted by length, then literals. From
    /// [`analyze_for_synthesis`], covered instances have none.
    pub clauses: ClauseDb,
    /// Instances violated at a corner, ascending by `(instance, corner)`. They contribute no
    /// clause.
    pub unsafe_instances: Vec<UnsafeInstance>,
    /// Counters.
    pub stats: Stats,
}

/// The result of [`synthesize`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    /// Updates grouped by level; `levels[0]` is applied first, ascending ids inside a level.
    pub levels: Vec<Vec<UpdateId>>,
    /// The levels concatenated.
    pub sequence: Vec<UpdateId>,
    /// The normalized clauses.
    pub clauses: ClauseDb,
    /// Counters.
    pub stats: Stats,
}

/// Why no order was produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The initial or target configuration is unsafe.
    Unsafe {
        /// The violated instances with their corners.
        instances: Vec<UnsafeInstance>,
    },
    /// The cover of one instance's violation has too many cubes.
    TooManyCubes {
        /// The instance.
        instance: usize,
        /// The limit.
        limit: usize,
    },
    /// A task exceeded the BDD node budget.
    TaskTooLarge {
        /// The task, in words.
        what: String,
        /// The limit.
        limit: usize,
    },
    /// The stringent rules are cyclic and [`Options::fallback`] is off: `updates[i]` must
    /// precede `updates[(i + 1) % len]` because of the clause `clauses[i]` of instance
    /// `instances[i]`.
    NoStringentOrder {
        /// The updates on the cycle.
        updates: Vec<UpdateId>,
        /// For each step, a clause that forces it.
        clauses: Vec<Vec<Lit>>,
        /// For each step, the instance that produced the clause.
        instances: Vec<u32>,
    },
    /// No order of the updates keeps every intermediate configuration safe: the exact search
    /// on the A-B rules found a subset of the rules that no order satisfies.
    NoSafeOrder {
        /// The rules of the subset, in database order of the normalized rules.
        clauses: Vec<Vec<Lit>>,
        /// For each rule, the instance that produced it.
        instances: Vec<u32>,
        /// Every subset with one rule less has an order. When false, the subset was not
        /// shrunk to a minimal one within the search's bounds.
        minimal: bool,
        /// Counters of the search.
        fallback: Box<FallbackStats>,
    },
    /// The exact search on the A-B rules spent its conflict budget
    /// ([`Options::max_conflicts`]) without a verdict.
    SearchBudget {
        /// The budget.
        limit: u64,
        /// Counters of the search up to that point.
        fallback: Box<FallbackStats>,
    },
    /// The route multiplexing graph has a cycle: the client relation of the two configurations
    /// taken together is cyclic (design.md, section 9).
    RmgCycle {
        /// Routers on the cycle.
        routers: Vec<RouterId>,
    },
    /// The input needs something this version does not implement.
    Unsupported {
        /// What, in words.
        what: String,
    },
    /// The worker pool could not be created.
    ThreadPool {
        /// The reason.
        message: String,
    },
}

impl Error {
    /// The error with router, update and property names from `net`.
    pub fn describe<'a>(&'a self, net: &'a Network) -> Describe<'a> {
        Describe {
            err: self,
            net: Some(net),
        }
    }
}

/// An [`Error`] together with the network that names its ids; see [`Error::describe`].
pub struct Describe<'a> {
    err: &'a Error,
    net: Option<&'a Network>,
}

impl fmt::Display for Describe<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let net = self.net;
        let upd = |u: UpdateId| match net {
            Some(n) if (u as usize) < n.num_updates() => n.update_name(u).to_string(),
            _ => format!("update {u}"),
        };
        let inst = |i: usize| match net {
            Some(n) if i < n.properties.len() => {
                format!("{} ({})", i, n.describe_property(&n.properties[i]))
            }
            _ => format!("{i}"),
        };
        let clause = |c: &[Lit]| {
            c.iter()
                .map(|l| {
                    if l.is_positive() {
                        upd(l.update())
                    } else {
                        format!("NOT {}", upd(l.update()))
                    }
                })
                .collect::<Vec<_>>()
                .join(" AND ")
        };
        match self.err {
            Error::Unsafe { instances } => {
                write!(f, "the initial or target configuration is unsafe:")?;
                for u in instances {
                    let corner = match u.corner {
                        Corner::Initial => "initial",
                        Corner::Target => "target",
                    };
                    write!(
                        f,
                        " instance {} violated in the {corner} configuration;",
                        inst(u.instance)
                    )?;
                }
                Ok(())
            }
            Error::TooManyCubes { instance, limit } => write!(
                f,
                "the violation of instance {} has more than {limit} cubes",
                inst(*instance)
            ),
            Error::TaskTooLarge { what, limit } => {
                write!(f, "{what} exceeded the budget of {limit} BDD nodes")
            }
            Error::NoStringentOrder {
                updates,
                clauses,
                instances,
            } => {
                write!(f, "the stringent rules are cyclic:")?;
                for (i, u) in updates.iter().enumerate() {
                    let next = updates[(i + 1) % updates.len()];
                    write!(
                        f,
                        " {} before {} (clause {} of instance {});",
                        upd(*u),
                        upd(next),
                        clause(&clauses[i]),
                        inst(instances[i] as usize)
                    )?;
                }
                Ok(())
            }
            Error::NoSafeOrder {
                clauses,
                instances,
                minimal,
                ..
            } => {
                if *minimal {
                    write!(
                        f,
                        "no update order is safe; these {} rules exclude each other:",
                        clauses.len()
                    )?;
                } else {
                    write!(
                        f,
                        "no update order is safe; these {} rules admit no order (not shrunk to a \
                         minimal set):",
                        clauses.len()
                    )?;
                }
                for (c, &i) in clauses.iter().zip(instances) {
                    write!(f, " clause {} of instance {};", clause(c), inst(i as usize))?;
                }
                Ok(())
            }
            Error::SearchBudget { limit, .. } => write!(
                f,
                "the exact search on the A-B rules exceeded the budget of {limit} conflicts"
            ),
            Error::RmgCycle { routers } => {
                let names: Vec<String> = routers
                    .iter()
                    .map(|&r| match net {
                        Some(n) if (r as usize) < n.num_routers() => n.router_name(r).to_string(),
                        _ => format!("router {r}"),
                    })
                    .collect();
                write!(
                    f,
                    "the route multiplexing graph has a cycle through {}",
                    names.join(", ")
                )
            }
            Error::Unsupported { what } => write!(f, "unsupported: {what}"),
            Error::ThreadPool { message } => write!(f, "cannot create the worker pool: {message}"),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Describe {
            err: self,
            net: None,
        }
        .fmt(f)
    }
}

impl std::error::Error for Error {}

/// What a task computes. One variant per executor; the BGP executor adds its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskKind {
    /// Reachability on the contracted [`connectivity`] graph towards one component.
    Connectivity {
        /// The destination's component.
        dest_comp: u32,
    },
    /// The weighted IGP towards one router, for waypoint and multi-path instances.
    Igp {
        /// The destination router.
        dest: RouterId,
    },
    /// BGP prefix classes with the same egress routers (design.md, section 9).
    Bgp {
        /// Index into [`BgpSlice::tasks`].
        task: u32,
    },
    /// One prefix class of a network with eBGP sessions (design.md, section 9, "eBGP fabrics").
    Ebgp {
        /// Index into [`Slice::ebgp`].
        class: u32,
    },
}

/// One independent unit of symbolic execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    /// The executor and its destination.
    pub kind: TaskKind,
    /// The property instances it decides, ascending.
    pub instances: Vec<u32>,
}

/// The tasks of a network and what slicing decided without running anything.
#[derive(Clone, Debug)]
pub struct Slice {
    /// Tasks in a deterministic order: connectivity tasks by component, then IGP tasks by
    /// destination, then BGP tasks by egress set or eBGP tasks by class.
    pub tasks: Vec<Task>,
    /// Instances found unsafe without a task (reachability between components that no update
    /// can join).
    pub static_unsafe: Vec<UnsafeInstance>,
    /// The contracted graph, if some reachability instance or a prefix destination needed it.
    pub connectivity: Option<Connectivity>,
    /// Classes and tasks of the prefix destinations, if there are any and the network has no
    /// eBGP sessions between its routers.
    pub bgp: Option<BgpSlice>,
    /// Classes of the prefix destinations of a network with such sessions.
    pub ebgp: Vec<ebgp::Class>,
}

/// Groups the property instances of `net` into tasks (design.md, section 10, step 1).
///
/// - Reachability to router `d`: decided statically when source and destination are in one
///   component of the always-present links (never violated) or when no link of the contracted
///   graph exists (violated everywhere); otherwise one connectivity task per destination
///   component.
/// - Waypoint and multi-path to router `d`: one weighted IGP task per `d`, the sources being
///   the early-exit targets.
/// - Prefix destinations: classes of prefixes with identical external facts, grouped into one
///   BGP task per set of egress routers ([`bgp::slice`]); with eBGP sessions between the
///   routers, one task per class ([`ebgp::slice`]), which can find the network unsupported.
pub fn slice(net: &Network) -> Result<Slice, Error> {
    let fabric = !net.ebgp.is_empty();
    let need_conn = net.properties.iter().any(|p| match p.dst {
        Target::Router(_) => p.kind == PropertyKind::Reachability,
        Target::Prefix(_) => !fabric,
    });
    let conn = need_conn.then(|| connectivity(net));
    let mut reach: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut weighted: BTreeMap<RouterId, Vec<u32>> = BTreeMap::new();
    let mut static_unsafe = Vec::new();
    for (i, p) in net.properties.iter().enumerate() {
        let Target::Router(d) = p.dst else {
            // Prefix destinations: BGP or eBGP tasks below.
            continue;
        };
        match p.kind {
            PropertyKind::Reachability => {
                let c = conn.as_ref().expect("connectivity built for reachability");
                let (cs, cd) = (c.comp_of[p.src as usize], c.comp_of[d as usize]);
                if cs == cd {
                    // Joined by links present in every state: never violated.
                } else if c.graph.num_links() == 0 {
                    // No update can join the two components: violated in every state.
                    for corner in [Corner::Initial, Corner::Target] {
                        static_unsafe.push(UnsafeInstance {
                            instance: i,
                            corner,
                        });
                    }
                } else {
                    reach.entry(cd).or_default().push(i as u32);
                }
            }
            PropertyKind::Waypoint { .. } | PropertyKind::MultiPath { .. } => {
                weighted.entry(d).or_default().push(i as u32);
            }
        }
    }
    let mut tasks: Vec<Task> = reach
        .into_iter()
        .map(|(dest_comp, instances)| Task {
            kind: TaskKind::Connectivity { dest_comp },
            instances,
        })
        .collect();
    tasks.extend(weighted.into_iter().map(|(dest, instances)| Task {
        kind: TaskKind::Igp { dest },
        instances,
    }));
    let bgp = match &conn {
        Some(c) if !fabric => bgp::slice(net, c),
        _ => None,
    };
    if let Some(b) = &bgp {
        tasks.extend(b.tasks.iter().enumerate().map(|(t, bt)| Task {
            kind: TaskKind::Bgp { task: t as u32 },
            instances: bt.instances.clone(),
        }));
    }
    let ebgp = if fabric {
        ebgp::slice(net).map_err(|what| Error::Unsupported { what })?
    } else {
        Vec::new()
    };
    tasks.extend(ebgp.iter().enumerate().map(|(c, class)| Task {
        kind: TaskKind::Ebgp { class: c as u32 },
        instances: class.instances.clone(),
    }));
    Ok(Slice {
        tasks,
        static_unsafe,
        connectivity: conn,
        bgp,
        ebgp,
    })
}

/// What one task produced.
#[derive(Clone, Debug, Default)]
pub struct TaskOutput {
    /// Clauses of all instances of the task.
    pub clauses: ClauseDb,
    /// `(instance, first clause, end)` per instance that produced clauses.
    pub spans: Vec<(u32, u32, u32)>,
    /// Instances violated at a corner.
    pub unsafe_instances: Vec<UnsafeInstance>,
    /// Counters.
    pub stats: TaskStats,
    /// Counters of the BGP executor.
    pub bgp_stats: BgpStats,
    /// Counters of the eBGP executor.
    pub ebgp_stats: EbgpStats,
    /// Waypoint instances deferred by the first round of [`analyze_for_synthesis`], in the
    /// order they were met.
    pub deferred: Vec<Deferred>,
    /// The cubes of their relaxed violations, provenance the instance; never exact clauses.
    pub relaxed: ClauseDb,
}

/// A waypoint instance whose exact violation was not computed: the cover of its relaxed
/// violation, which contains the exact one ([`bgp::relaxed_waypoint`]).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Deferred {
    /// The instance.
    pub instance: u32,
    /// `start..end` in [`TaskOutput::relaxed`]; `None` when the cover had more cubes than
    /// [`Options::max_cubes_per_property`], so that the instance counts as not covered.
    pub cover: Option<(u32, u32)>,
}

/// Which instances of a task are computed, and how.
#[derive(Copy, Clone, Debug)]
enum Mode<'a> {
    /// Every instance, exactly.
    Exact,
    /// Every instance; with a dynamic IGP graph, waypoint instances towards prefixes whose
    /// violation needs a label DAG are deferred instead (never those read by egress,
    /// [`Options::egress_waypoints`], which need none).
    Defer,
    /// Only these instances (ascending), exactly.
    Only(&'a [u32]),
}

impl Mode<'_> {
    fn wants(&self, i: u32) -> bool {
        match self {
            Mode::Only(list) => list.binary_search(&i).is_ok(),
            Mode::Exact | Mode::Defer => true,
        }
    }
}

/// Read-only inputs shared by all tasks of one call.
struct Env<'a> {
    net: &'a Network,
    opts: &'a Options,
    graph: Option<Graph>,
    /// Block-cut tree of `graph`, to restrict IGP runs (`crate::blocks`).
    blocks: Option<BlockCut>,
    conn: Option<&'a Connectivity>,
    bgp: Option<&'a BgpSlice>,
    rmg: Option<Rmg>,
    ebgp: &'a [ebgp::Class],
    fabric: Option<Fabric>,
    /// Some link weight depends on an update ([`Graph::is_dynamic`]).
    dynamic: bool,
}

/// A worker's context and buffers, reused across the tasks it runs.
struct Worker {
    ctx: Ctx,
    igp: IgpScratch,
    dag: LabelDag,
    fwd: FwdScratch,
    targets: Vec<u32>,
    bgp: BgpScratch,
    ebgp: EbgpScratch,
    plan: IgpPlan,
}

impl Worker {
    fn new(num_updates: usize) -> Worker {
        Worker {
            ctx: Ctx::new(num_updates),
            igp: IgpScratch::new(),
            dag: LabelDag::new(),
            fwd: FwdScratch::new(),
            targets: Vec::new(),
            bgp: BgpScratch::new(),
            ebgp: EbgpScratch::new(),
            plan: IgpPlan::default(),
        }
    }
}

/// Fails if the main manager has overflowed its hard node limit ([`Ctx::set_node_budget`]):
/// every result computed since then is meaningless and must not leave the task.
fn check_overflow(ctx: &Ctx) -> Result<(), igp::TaskTooLarge> {
    if ctx.mgr.overflowed() {
        return Err(igp::TaskTooLarge {
            nodes: ctx.mgr.num_nodes(),
            limit: ctx.node_budget(),
        });
    }
    Ok(())
}

/// Corner checks and cover extraction for one instance (design.md, section 8). `too_large`
/// names the task when the node budget is exceeded: by an overflow of the main manager before
/// the violation is read, or by the cover extraction.
fn finish_instance(
    ctx: &mut Ctx,
    instance: u32,
    viol: Bdd,
    opts: &Options,
    out: &mut TaskOutput,
    too_large: &dyn Fn(igp::TaskTooLarge) -> Error,
) -> Result<(), Error> {
    check_overflow(ctx).map_err(too_large)?;
    let initial = ctx.mgr.eval_uniform(viol, false);
    let target = ctx.mgr.eval_uniform(viol, true);
    if initial || target {
        for (bad, corner) in [(initial, Corner::Initial), (target, Corner::Target)] {
            if bad {
                out.unsafe_instances.push(UnsafeInstance {
                    instance: instance as usize,
                    corner,
                });
            }
        }
        return Ok(());
    }
    if viol.is_false() {
        return Ok(());
    }
    let start = out.clauses.len() as u32;
    ctx.emit_clauses(
        viol,
        instance,
        opts.max_cubes_per_property,
        &mut out.clauses,
    )
    .map_err(|e| match e {
        CoverError::TooManyCubes { limit, .. } => Error::TooManyCubes {
            instance: instance as usize,
            limit,
        },
        CoverError::TooManyNodes { limit } => too_large(igp::TaskTooLarge {
            nodes: ctx.cover_nodes(),
            limit,
        }),
    })?;
    out.spans.push((instance, start, out.clauses.len() as u32));
    Ok(())
}

/// The states in which `p` is violated, where `dag` is the label DAG of a run towards its
/// destination that settled its source.
fn violation(ctx: &mut Ctx, dag: &LabelDag, p: &Property, fwd: &mut FwdScratch) -> Bdd {
    match p.kind {
        PropertyKind::Reachability => !dag.settled[p.src as usize],
        PropertyKind::Waypoint { via } => waypoint_violation(&mut ctx.mgr, dag, p.src, via, fwd),
        PropertyKind::MultiPath { min_paths } => {
            multipath_violation(&mut ctx.mgr, dag, p.src, min_paths, fwd)
        }
    }
}

/// The node budget after a finished instance of a connectivity, IGP or eBGP task, whose only
/// live handles are those of `dag`: over budget, collect with the DAG as the roots, and fail only
/// if the live nodes still take more than the share of the budget at which `igp::run` gives up.
///
/// Nothing else the task holds is read again: `fwd`'s handles are dropped here, the queues of
/// the IGP and eBGP scratch are emptied at the start of every run before they are read, clauses
/// hold no handles, and the violation was finished.
fn fit_budget(
    ctx: &mut Ctx,
    dag: &mut LabelDag,
    fwd: &mut FwdScratch,
    max: usize,
) -> Result<(), igp::TaskTooLarge> {
    check_overflow(ctx)?;
    if ctx.mgr.num_nodes() <= max {
        return Ok(());
    }
    fwd.forget_handles();
    igp::collect_keeping(ctx, dag);
    ctx.stats.budget_collections += 1;
    let nodes = ctx.mgr.num_nodes();
    if nodes > max - max / 8 {
        return Err(igp::TaskTooLarge { nodes, limit: max });
    }
    Ok(())
}

fn run_task(
    w: &mut Worker,
    env: &Env<'_>,
    task: &Task,
    mode: Mode<'_>,
) -> Result<TaskOutput, Error> {
    let Worker {
        ctx,
        igp: scratch,
        dag,
        fwd,
        targets,
        bgp: bscratch,
        ebgp: escratch,
        plan,
    } = w;
    ctx.reset();
    ctx.set_node_budget(env.opts.max_bdd_nodes);
    ctx.set_cover_order(env.opts.cover_order);
    ctx.set_small_covers(env.opts.small_covers);
    let net = env.net;
    // The connectivity, IGP and eBGP tasks below hold no guard besides the run's own output
    // while a run is in progress, so their runs may collect garbage. A BGP task holds route
    // guards and cached label DAGs across its IGP runs and must not.
    let iopts = IgpOptions {
        ecmp: env.opts.ecmp,
        max_nodes: env.opts.max_bdd_nodes,
        collect: true,
        order: env.opts.igp_order,
    };
    let mut out = TaskOutput::default();
    match task.kind {
        TaskKind::Connectivity { dest_comp } => {
            let conn = env.conn.expect("connectivity built for reachability tasks");
            targets.clear();
            targets.extend(
                task.instances
                    .iter()
                    .map(|&i| conn.comp_of[net.properties[i as usize].src as usize]),
            );
            targets.sort_unstable();
            targets.dedup();
            let too_large = |e: igp::TaskTooLarge| {
                let Target::Router(d) = net.properties[task.instances[0] as usize].dst else {
                    unreachable!()
                };
                Error::TaskTooLarge {
                    what: format!(
                        "the reachability task towards the component of {}",
                        net.router_name(d)
                    ),
                    limit: e.limit,
                }
            };
            igp::run(ctx, &conn.graph, dest_comp, targets, &iopts, scratch, dag)
                .map_err(too_large)?;
            for &i in &task.instances {
                let src = conn.comp_of[net.properties[i as usize].src as usize];
                // Reachability: violated where the source's component is not settled.
                let viol = !dag.settled[src as usize];
                finish_instance(ctx, i, viol, env.opts, &mut out, &too_large)?;
                fit_budget(ctx, dag, fwd, env.opts.max_bdd_nodes).map_err(too_large)?;
            }
        }
        TaskKind::Igp { dest } => {
            let graph = env.graph.as_ref().expect("IGP graph built for IGP tasks");
            let bc = env
                .blocks
                .as_ref()
                .expect("block-cut tree built for IGP tasks");
            // Restricted runs and static verdicts from the block-cut tree (`crate::blocks`).
            let props: Vec<(u32, Property)> = task
                .instances
                .iter()
                .map(|&i| (i, net.properties[i as usize]))
                .collect();
            plan_igp_task(bc, dest, &props, plan);
            let too_large = |e: igp::TaskTooLarge| Error::TaskTooLarge {
                what: format!("the IGP task towards {}", net.router_name(dest)),
                limit: e.limit,
            };
            for &(i, always) in &plan.decided {
                // Constant violations create no node, so the budget cannot be passed here
                // (and `dag` still belongs to an earlier task: it must not be a root).
                let viol = if always { Bdd::TRUE } else { Bdd::FALSE };
                finish_instance(ctx, i, viol, env.opts, &mut out, &too_large)?;
            }
            for run in &plan.runs {
                // Every run starts from an empty manager; the task's counters add up. The
                // pipeline reads the DAG only from the targets (`p.src` is a target of its run),
                // which is what makes the refined run exact.
                let rounds = if env.opts.igp_refine {
                    igp::run_refined(
                        ctx,
                        graph,
                        run.dest,
                        &run.targets,
                        Some(&run.nodes),
                        &iopts,
                        scratch,
                        dag,
                    )
                    .map_err(too_large)?
                } else {
                    let stats = ctx.stats;
                    ctx.reset();
                    ctx.stats = stats;
                    igp::run_within(
                        ctx,
                        graph,
                        run.dest,
                        &run.targets,
                        &run.nodes,
                        &iopts,
                        scratch,
                        dag,
                    )
                    .map_err(too_large)?;
                    1
                };
                ctx.stats.igp_rounds += u64::from(rounds);
                for &(i, p) in &run.items {
                    let viol = violation(ctx, dag, &p, fwd);
                    finish_instance(ctx, i, viol, env.opts, &mut out, &too_large)?;
                    fit_budget(ctx, dag, fwd, env.opts.max_bdd_nodes).map_err(too_large)?;
                }
            }
        }
        TaskKind::Bgp { task: t } => {
            let sl = env.bgp.expect("BGP slice built for BGP tasks");
            let benv = BgpEnv {
                rmg: env.rmg.as_ref().expect("RMG built for BGP tasks"),
                graph: env.graph.as_ref().expect("IGP graph built for BGP tasks"),
                conn: env.conn.expect("connectivity built for BGP tasks"),
                reach: sl.reach,
                igp: IgpOptions {
                    collect: false,
                    ..iopts
                },
            };
            let bt = &sl.tasks[t as usize];
            let too_large = |e: igp::TaskTooLarge| {
                let first = sl.classes[bt.classes[0] as usize].prefixes[0];
                let count: usize = bt
                    .classes
                    .iter()
                    .map(|&c| sl.classes[c as usize].prefixes.len())
                    .sum();
                Error::TaskTooLarge {
                    what: format!(
                        "the BGP task for prefix {}{}",
                        net.prefix_name(first),
                        if count > 1 {
                            format!(" and {} more", count - 1)
                        } else {
                            String::new()
                        }
                    ),
                    limit: e.limit,
                }
            };
            let by_egress = |class: &bgp::Class, p: &Property| {
                env.opts.egress_waypoints && bgp::waypoint_announces(class, p)
            };
            // The label DAGs of the properties only need to be complete for the sources that
            // ask (design.md, section 7, early exit and corridor). In the first round of the
            // lazy pipeline this includes the sources of instances that end up deferred.
            // Instances read by egress read no DAG; their sources would only widen the
            // corridor of the runs that other instances trigger.
            targets.clear();
            for &c in &bt.classes {
                let class = &sl.classes[c as usize];
                targets.extend(
                    class
                        .instances
                        .iter()
                        .filter(|&&i| mode.wants(i))
                        .filter_map(|&i| {
                            let p = &net.properties[i as usize];
                            (matches!(
                                p.kind,
                                PropertyKind::Waypoint { .. } | PropertyKind::MultiPath { .. }
                            ) && !by_egress(class, p))
                            .then_some(p.src)
                        }),
                );
            }
            bscratch.begin_task(&benv);
            bscratch.set_property_targets(targets);
            // With a static graph the label DAGs are concrete and cheap: nothing is deferred.
            let defer = matches!(mode, Mode::Defer) && env.dynamic;
            let max = env.opts.max_bdd_nodes;
            let budget = |ctx: &Ctx| {
                check_overflow(ctx).map_err(too_large)?;
                let nodes = ctx.mgr.num_nodes();
                if nodes > max {
                    Err(too_large(igp::TaskTooLarge { nodes, limit: max }))
                } else {
                    Ok(())
                }
            };
            for &c in &bt.classes {
                let class = &sl.classes[c as usize];
                if !class.instances.iter().any(|&i| mode.wants(i)) {
                    continue;
                }
                bgp::run_class(ctx, &benv, class, bscratch).map_err(too_large)?;
                for &i in &class.instances {
                    if !mode.wants(i) {
                        continue;
                    }
                    let p = net.properties[i as usize];
                    if by_egress(class, &p) {
                        // Needs no label DAG, so deferring it would gain nothing.
                        let viol = bgp::egress_waypoint(ctx, class, bscratch, &p);
                        finish_instance(ctx, i, viol, env.opts, &mut out, &too_large)?;
                        budget(ctx)?;
                        continue;
                    }
                    if defer {
                        if let Some(relaxed) = bgp::relaxed_waypoint(ctx, class, bscratch, &p) {
                            budget(ctx)?;
                            let start = out.relaxed.len() as u32;
                            let cubes = ctx.stats.cubes;
                            // A cover over the cube limit or over the node budget leaves the
                            // instance not covered: the second round computes it exactly.
                            let fits = ctx
                                .emit_clauses(
                                    relaxed,
                                    i,
                                    env.opts.max_cubes_per_property,
                                    &mut out.relaxed,
                                )
                                .is_ok();
                            ctx.stats.relaxed_cubes += ctx.stats.cubes - cubes;
                            ctx.stats.cubes = cubes;
                            out.deferred.push(Deferred {
                                instance: i,
                                cover: fits.then(|| (start, out.relaxed.len() as u32)),
                            });
                            budget(ctx)?;
                            continue;
                        }
                    }
                    let viol =
                        bgp::violation(ctx, &benv, class, bscratch, &p).map_err(too_large)?;
                    finish_instance(ctx, i, viol, env.opts, &mut out, &too_large)?;
                    budget(ctx)?;
                }
            }
            out.bgp_stats = bscratch.stats;
        }
        TaskKind::Ebgp { class: c } => {
            let class = &env.ebgp[c as usize];
            let fabric = env.fabric.as_ref().expect("fabric built for eBGP tasks");
            let too_large = |e: igp::TaskTooLarge| Error::TaskTooLarge {
                what: format!(
                    "the eBGP task for prefix {}{}",
                    net.prefix_name(class.prefixes[0]),
                    match class.prefixes.len() {
                        1 => String::new(),
                        n => format!(" and {} more", n - 1),
                    }
                ),
                limit: e.limit,
            };
            targets.clear();
            targets.extend(
                task.instances
                    .iter()
                    .map(|&i| net.properties[i as usize].src),
            );
            escratch.stats = EbgpStats::default();
            ebgp::run(ctx, fabric, &class.origins, targets, &iopts, escratch, dag)
                .map_err(too_large)?;
            for &i in &task.instances {
                let viol = violation(ctx, dag, &net.properties[i as usize], fwd);
                finish_instance(ctx, i, viol, env.opts, &mut out, &too_large)?;
                fit_budget(ctx, dag, fwd, env.opts.max_bdd_nodes).map_err(too_large)?;
            }
            out.ebgp_stats = escratch.stats;
        }
    }
    // Every result above was checked for an overflow before it was read (`finish_instance`,
    // `fit_budget`, the BGP budget check). This guards the invariant against later changes: an
    // overflowed manager returns FALSE, which would read as "no violation".
    assert!(
        !ctx.mgr.overflowed(),
        "a task ended with an overflowed BDD manager"
    );
    out.stats = ctx.stats;
    Ok(out)
}

/// Computes the clauses of every property instance and the instances that are unsafe at a
/// corner (design.md, sections 8 and 10). Every instance is computed exactly, whatever
/// [`Options::skip_covered`] says, under the reading that [`Options::egress_waypoints`] selects.
pub fn analyze(net: &Network, opts: &Options) -> Result<Analysis, Error> {
    run_pipeline(net, opts, false)
}

/// What [`synthesize`] works from: as [`analyze`], except that with [`Options::skip_covered`]
/// the waypoint instances towards prefixes that other instances cover contribute no clause.
///
/// **First round.** With a dynamic IGP graph, a BGP task defers each waypoint instance whose
/// violation needs a label DAG (`bgp::violation`) and extracts instead the cover of its relaxed
/// violation ([`bgp::relaxed_waypoint`]), which contains the exact one. Every other instance is
/// computed exactly, among them the instances read by egress ([`Options::egress_waypoints`]): their
/// violation is the relaxed one, so they need no label DAG and are never deferred, and their
/// clauses can cover deferred instances like any other exact clauses. **Cover check.** Let `E` be
/// the exact clauses of the first round. A deferred instance is *covered* when every cube of its
/// relaxed cover is a superset of some clause of `E` ([`SubsumptionIndex`]). Its violation then
/// lies inside the union of the clauses of `E`: a sequence that makes no clause of `E` true never
/// violates it, so its own clauses are not needed. No clause of `E` contains the initial or the
/// target state (an instance violated at a corner contributes no clause), so a covered instance is
/// safe at both corners and the list of unsafe instances is that of [`analyze`]. **Second round.**
/// The deferred instances that are not covered (including those whose relaxed cover exceeded
/// [`Options::max_cubes_per_property`]) are computed exactly, one task per BGP task that has such
/// instances, propagating only the classes they need.
///
/// The clauses are those of [`analyze`] without the covered instances: every other instance
/// has a prime irredundant cover of its exact violation, in instance order. For an instance of
/// the second round the cover can be a different one where the violation has several, because
/// that task meets the updates, and so allocates its variables, in another order. The clauses
/// are true in the same states as those of [`analyze`]. After normalization the rules can still
/// differ in both directions: the clauses of a covered instance are gone, and a clause that
/// only one of them subsumed stays. Like [`analyze`], the result does not depend on timing or
/// on the thread count.
pub fn analyze_for_synthesis(net: &Network, opts: &Options) -> Result<Analysis, Error> {
    run_pipeline(net, opts, opts.skip_covered)
}

/// Runs `jobs` on the pool, each worker with its own reused context. Returns the outputs in
/// job order, or the error of the first failing job in job order: jobs after a failed one are
/// skipped, every job before it still runs, so the error does not depend on the thread count.
fn run_jobs(
    pool: &rayon::ThreadPool,
    workers: &[Mutex<Option<Worker>>],
    env: &Env<'_>,
    jobs: &[(&Task, Mode<'_>)],
) -> Result<Vec<TaskOutput>, Error> {
    let nu = env.net.num_updates();
    let first_failed = AtomicUsize::new(usize::MAX);
    let results: Vec<Option<Result<TaskOutput, Error>>> = pool.install(|| {
        jobs.par_iter()
            .enumerate()
            .with_max_len(1)
            .map(|(t, &(task, mode))| {
                if t > first_failed.load(AtomicOrdering::Relaxed) {
                    return None;
                }
                let idx = rayon::current_thread_index().expect("inside the pool");
                // One worker per thread: the lock is never contended.
                let mut slot = workers[idx].lock().expect("worker lock poisoned");
                let w = slot.get_or_insert_with(|| Worker::new(nu));
                let r = run_task(w, env, task, mode);
                if r.is_err() {
                    first_failed.fetch_min(t, AtomicOrdering::Relaxed);
                }
                Some(r)
            })
            .collect()
    });
    // The first failing job in job order, whatever the thread count. A skipped job always
    // follows a failed one.
    results
        .into_iter()
        .map(|r| r.expect("a job is skipped only after a failed job"))
        .collect()
}

/// [`analyze`] (`lazy` false) and [`analyze_for_synthesis`] (`lazy` true).
fn run_pipeline(net: &Network, opts: &Options, lazy: bool) -> Result<Analysis, Error> {
    let mut stats = Stats::default();
    let t0 = Instant::now();
    let sl = slice(net)?;
    let need_graph = sl
        .tasks
        .iter()
        .any(|t| matches!(t.kind, TaskKind::Igp { .. } | TaskKind::Bgp { .. }));
    // The block-cut tree only serves the weighted IGP tasks of internal destinations.
    let need_blocks = sl
        .tasks
        .iter()
        .any(|t| matches!(t.kind, TaskKind::Igp { .. }));
    let tr = Instant::now();
    let rmg = match &sl.bgp {
        Some(_) => Some(Rmg::new(net).map_err(|c| Error::RmgCycle { routers: c.routers })?),
        None => None,
    };
    stats.time_rmg = tr.elapsed();
    if let Some(r) = &rmg {
        stats.rmg_nodes = r.num_nodes();
        stats.rmg_edges = r.num_edges();
    }
    let graph = need_graph.then(|| Graph::from_network(net));
    let env = Env {
        net,
        opts,
        blocks: if need_blocks {
            graph.as_ref().map(BlockCut::new)
        } else {
            None
        },
        dynamic: graph.as_ref().is_some_and(Graph::is_dynamic),
        graph,
        conn: sl.connectivity.as_ref(),
        bgp: sl.bgp.as_ref(),
        rmg,
        fabric: (!sl.ebgp.is_empty()).then(|| Fabric::new(net)),
        ebgp: &sl.ebgp,
    };
    if opts.egress_waypoints {
        if let Some(b) = &sl.bgp {
            stats.egress_waypoint_instances = b
                .classes
                .iter()
                .map(|c| {
                    c.instances
                        .iter()
                        .filter(|&&i| bgp::waypoint_announces(c, &net.properties[i as usize]))
                        .count()
                })
                .sum();
        }
    }
    stats.time_slice = t0.elapsed();

    let t1 = Instant::now();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(opts.threads)
        .stack_size(WORKER_STACK)
        .build()
        .map_err(|e| Error::ThreadPool {
            message: e.to_string(),
        })?;
    let nthreads = pool.current_num_threads();
    let workers: Vec<Mutex<Option<Worker>>> = (0..nthreads).map(|_| Mutex::new(None)).collect();
    let mode = if lazy { Mode::Defer } else { Mode::Exact };
    let jobs: Vec<(&Task, Mode<'_>)> = sl.tasks.iter().map(|t| (t, mode)).collect();
    let mut outputs = run_jobs(&pool, &workers, &env, &jobs)?;
    stats.time_run = t1.elapsed();
    stats.threads = nthreads;
    stats.tasks = sl.tasks.len();

    let t2 = Instant::now();
    let mut unsafe_instances = sl.static_unsafe;
    // (instance, output, start, end): the clause spans of every exactly computed instance.
    let mut spans: Vec<(u32, usize, u32, u32)> = Vec::new();
    let mut ts = TaskStats::default();
    let mut bs = BgpStats::default();
    let mut es = EbgpStats::default();
    let mut merge = |outputs: &[TaskOutput], base: usize, spans: &mut Vec<_>| {
        for (t, o) in outputs.iter().enumerate() {
            ts.add(&o.stats);
            bs.add(&o.bgp_stats);
            es.add(&o.ebgp_stats);
            unsafe_instances.extend_from_slice(&o.unsafe_instances);
            spans.extend(o.spans.iter().map(|&(i, s, e)| (i, base + t, s, e)));
        }
    };
    merge(&outputs, 0, &mut spans);
    let build = |spans: &mut Vec<(u32, usize, u32, u32)>, outputs: &[TaskOutput]| {
        spans.sort_unstable();
        let total: usize = spans.iter().map(|&(_, _, s, e)| (e - s) as usize).sum();
        let mut db = ClauseDb::with_capacity(total, 0);
        for &(i, t, s, e) in spans.iter() {
            let o = &outputs[t].clauses;
            for c in s..e {
                db.push(o.clause(c as usize), i);
            }
        }
        db
    };
    let mut clauses = build(&mut spans, &outputs);
    stats.time_merge = t2.elapsed();

    let deferred: usize = outputs.iter().map(|o| o.deferred.len()).sum();
    if deferred > 0 {
        let tc = Instant::now();
        let index = SubsumptionIndex::new(&clauses);
        // Per first-round output: its deferred instances that are not covered, ascending.
        let mut rerun: Vec<(usize, Vec<u32>)> = Vec::new();
        let mut covered = 0usize;
        for (t, o) in outputs.iter().enumerate() {
            let mut left: Vec<u32> = o
                .deferred
                .iter()
                .filter(|d| {
                    let is_covered = d.cover.is_some_and(|(s, e)| {
                        (s..e).all(|c| index.subsumes(o.relaxed.clause(c as usize)))
                    });
                    covered += usize::from(is_covered);
                    !is_covered
                })
                .map(|d| d.instance)
                .collect();
            if !left.is_empty() {
                left.sort_unstable();
                rerun.push((t, left));
            }
        }
        drop(index);
        stats.deferred_instances = deferred;
        stats.covered_instances = covered;
        stats.time_cover = tc.elapsed();

        if !rerun.is_empty() {
            let t3 = Instant::now();
            let jobs: Vec<(&Task, Mode<'_>)> = rerun
                .iter()
                .map(|(t, list)| (&sl.tasks[*t], Mode::Only(list)))
                .collect();
            let second = run_jobs(&pool, &workers, &env, &jobs)?;
            stats.rerun_tasks = second.len();
            stats.time_rerun = t3.elapsed();
            let t4 = Instant::now();
            let base = outputs.len();
            merge(&second, base, &mut spans);
            outputs.extend(second);
            clauses = build(&mut spans, &outputs);
            stats.time_merge += t4.elapsed();
        }
    }
    unsafe_instances.sort_unstable();

    for w in workers {
        if let Some(w) = w.into_inner().expect("worker lock poisoned") {
            let b = w.ctx.mgr.stats();
            let c = w.ctx.cover_stats();
            stats.bdd_nodes_created += b.nodes_created + c.nodes_created;
            stats.peak_nodes = stats.peak_nodes.max(b.peak_nodes).max(c.peak_nodes);
            stats.cover_peak_nodes = stats.cover_peak_nodes.max(c.peak_nodes);
            stats.cache_lookups += b.cache_lookups + c.cache_lookups;
            stats.cache_hits += b.cache_hits + c.cache_hits;
        }
    }
    stats.labels = ts.labels;
    stats.heap_pushes = ts.heap_pushes;
    stats.pruned_pushes = ts.pruned_pushes;
    stats.cubes = ts.cubes;
    stats.relaxed_cubes = ts.relaxed_cubes;
    stats.budget_collections = ts.budget_collections;
    stats.cover_collections = ts.cover_collections;
    stats.bgp_classes = bs.classes;
    stats.bgp_collapsed_classes = bs.collapsed_classes;
    stats.rmg_nodes_visited = bs.nodes_visited;
    stats.bgp_pushes = bs.pushes;
    stats.bgp_candidates = bs.candidates;
    stats.bgp_sweeps = bs.sweeps;
    stats.bgp_cost_tiers = bs.cost_tiers;
    stats.bgp_igp_runs = bs.igp_runs;
    stats.bgp_targeted_runs = bs.targeted_runs;
    stats.ebgp_classes = es.classes;
    stats.ebgp_labels = es.labels;
    stats.ebgp_announcements = es.announcements;
    stats.igp_rounds = ts.igp_rounds;
    stats.cover_rebuilds = ts.cover_rebuilds;
    stats.cover_rebuilds_used = ts.cover_rebuilds_used;
    stats.small_covers = ts.small_covers;
    stats.clauses_raw = clauses.len();
    Ok(Analysis {
        clauses,
        unsafe_instances,
        stats,
    })
}

/// Computes an update order in which every intermediate configuration satisfies every property
/// instance (design.md, section 10, step 3).
///
/// The clauses come from [`analyze_for_synthesis`]: with [`Options::skip_covered`] (the
/// default), covered waypoint instances contribute none. The level-based synthesis on the
/// stringent rules runs first; when they are cyclic and [`Options::fallback`] is on, the exact
/// search on the A-B rules decides.
pub fn synthesize(net: &Network, opts: &Options) -> Result<Output, Error> {
    synthesize_with(net, opts, &mut |_| {})
}

/// [`synthesize`], handing the normalized rules to `on_rules` on the way.
///
/// `on_rules` is called exactly once, after the check of the end configurations and before any
/// ordering, so also when the ordering then fails. It is not called when an end configuration
/// is unsafe or the analysis fails.
pub fn synthesize_with(
    net: &Network,
    opts: &Options,
    on_rules: &mut dyn FnMut(&ClauseDb),
) -> Result<Output, Error> {
    let a = analyze_for_synthesis(net, opts)?;
    if !a.unsafe_instances.is_empty() {
        return Err(Error::Unsafe {
            instances: a.unsafe_instances,
        });
    }
    let mut stats = a.stats;
    let t = Instant::now();
    let mut clauses = a.clauses;
    clauses.normalize();
    stats.time_normalize = t.elapsed();
    on_rules(&clauses);
    let tl = Instant::now();
    let n = net.num_updates();
    let attempt = synthesize_levels(&clauses, n);
    stats.time_levels = tl.elapsed();
    let levels = match attempt {
        Ok(l) => l,
        Err(SynthError::Cycle {
            updates,
            clauses: cs,
        }) => {
            if !opts.fallback {
                return Err(Error::NoStringentOrder {
                    updates,
                    clauses: cs.iter().map(|&c| clauses.clause(c).to_vec()).collect(),
                    instances: cs.iter().map(|&c| clauses.provenance(c)).collect(),
                });
            }
            let tf = Instant::now();
            let ab = synthesize_ab(
                &clauses,
                n,
                &AbOptions {
                    max_conflicts: opts.max_conflicts,
                    search: opts.fallback_search,
                    max_dead_ends: opts.max_dead_ends,
                    threads: opts.threads,
                },
            );
            let time = tf.elapsed();
            match ab {
                Ok(o) => {
                    stats.fallback = Some(FallbackStats::new(&o.stats, time, opts.fallback_search));
                    o.levels
                }
                Err(AbError::Unsatisfiable {
                    clauses: cs,
                    minimal,
                    stats: s,
                }) => {
                    return Err(Error::NoSafeOrder {
                        clauses: cs.iter().map(|&c| clauses.clause(c).to_vec()).collect(),
                        instances: cs.iter().map(|&c| clauses.provenance(c)).collect(),
                        minimal,
                        fallback: Box::new(FallbackStats::new(&s, time, opts.fallback_search)),
                    })
                }
                Err(AbError::Budget { stats: s }) => {
                    return Err(Error::SearchBudget {
                        limit: opts.max_conflicts,
                        fallback: Box::new(FallbackStats::new(&s, time, opts.fallback_search)),
                    })
                }
                // The same input checks as `synthesize_levels`, which accepted the clauses.
                Err(e) => {
                    panic!("clauses passed the corner checks but the search rejects them: {e}")
                }
            }
        }
        // Corner checks guarantee a positive and a negative literal in every clause, and
        // literals come from update ids of this network.
        Err(e) => panic!("clauses passed the corner checks but synthesis rejects them: {e}"),
    };
    let tc = Instant::now();
    let seq = sequence(&levels);
    if let Err(e) = check_sequence(&clauses, &seq, n) {
        panic!("the synthesized sequence violates a clause: {e}");
    }
    stats.clauses = clauses.len();
    stats.levels = levels.levels.len();
    stats.time_check = tc.elapsed();
    stats.time_synth = t.elapsed();
    Ok(Output {
        levels: levels.levels,
        sequence: seq,
        clauses,
        stats,
    })
}
