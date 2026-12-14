//! Slicing, the parallel run, merging and synthesis (design.md, section 10).
//!
//! 1. **Slice** the property instances into independent [`Task`]s from the model alone. Prefix
//!    destinations become BGP tasks (design.md, section 9); their route multiplexing graph is
//!    built once per call and shared read-only by all of them.
//! 2. **Run** the tasks on a rayon pool created for the call, one [`Ctx`] per worker, reset at
//!    the start of every task. Results are collected in task order.
//! 3. **Merge** the clauses into one database in instance order. [`synthesize`] then
//!    normalizes, layers the stringent rules and checks the sequence.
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
use cursor_model::{Network, PropertyKind, RouterId, Target, UpdateId};
use cursor_rules::{check_sequence, sequence, synthesize_levels, ClauseDb, Lit, SynthError};
use rayon::prelude::*;
use serde::Serialize;

use crate::bgp::{self, BgpEnv, BgpScratch, BgpSlice, BgpStats, Rmg};
use crate::blocks::{plan_igp_task, BlockCut, IgpPlan};
use crate::fwd::{multipath_violation, waypoint_violation, FwdScratch};
use crate::igp::{self, connectivity, Connectivity, Graph, IgpOptions, IgpScratch, LabelDag};
use crate::sym::{Ctx, TaskStats};

/// Stack size of the pool's workers. BDD recursion depth is the number of variables on a path;
/// the stack is only reserved address space until it is touched.
const WORKER_STACK: usize = 256 << 20;

/// Options of [`analyze`] and [`synthesize`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Options {
    /// Worker threads; 0 means one per core.
    pub threads: usize,
    /// Equal-cost multi-path forwarding; otherwise one next hop per state, the lowest link id.
    pub ecmp: bool,
    /// Largest number of cubes the cover of one property instance's violation may have.
    pub max_cubes_per_property: usize,
    /// Largest number of BDD nodes one task may hold.
    pub max_bdd_nodes: usize,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            threads: 0,
            ecmp: true,
            max_cubes_per_property: 100_000,
            max_bdd_nodes: 1 << 25,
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
    /// Tasks run (static checks done while slicing do not count).
    pub tasks: usize,
    /// Worker threads of the pool.
    pub threads: usize,
    /// Labels created by the IGP executor.
    pub labels: u64,
    /// Heap pushes of the IGP executor.
    pub heap_pushes: u64,
    /// Pushes skipped by the cost bounds.
    pub pruned_pushes: u64,
    /// BDD nodes created, over all workers.
    pub bdd_nodes_created: u64,
    /// Largest number of nodes one worker's manager held at once.
    pub peak_nodes: usize,
    /// BDD operation-cache lookups.
    pub cache_lookups: u64,
    /// BDD operation-cache hits.
    pub cache_hits: u64,
    /// Cubes extracted from violations.
    pub cubes: u64,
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
    /// Slicing.
    pub time_slice: Duration,
    /// Building and sorting the route multiplexing graph (part of `time_slice`).
    pub time_rmg: Duration,
    /// Running the tasks.
    pub time_run: Duration,
    /// Merging the task results.
    pub time_merge: Duration,
    /// Normalization, levels and the sequence check.
    pub time_synth: Duration,
    /// Normalization (part of `time_synth`).
    pub time_normalize: Duration,
    /// Layering the stringent rules into levels (part of `time_synth`).
    pub time_levels: Duration,
    /// The sequence and its check against the clauses (part of `time_synth`).
    pub time_check: Duration,
}

/// The result of [`analyze`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Analysis {
    /// Raw clauses in instance order; the provenance is the index into `Network::properties`.
    /// Inside one instance clauses are sorted by length, then literals.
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
    /// The stringent rules are cyclic: `updates[i]` must precede `updates[(i + 1) % len]`
    /// because of the clause `clauses[i]` of instance `instances[i]`.
    NoStringentOrder {
        /// The updates on the cycle.
        updates: Vec<UpdateId>,
        /// For each step, a clause that forces it.
        clauses: Vec<Vec<Lit>>,
        /// For each step, the instance that produced the clause.
        instances: Vec<u32>,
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
    /// destination, then BGP tasks by egress set.
    pub tasks: Vec<Task>,
    /// Instances found unsafe without a task (reachability between components that no update
    /// can join).
    pub static_unsafe: Vec<UnsafeInstance>,
    /// The contracted graph, if some reachability instance or a prefix destination needed it.
    pub connectivity: Option<Connectivity>,
    /// Classes and tasks of the prefix destinations, if there are any.
    pub bgp: Option<BgpSlice>,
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
///   BGP task per set of egress routers ([`bgp::slice`]).
pub fn slice(net: &Network) -> Result<Slice, Error> {
    let need_conn = net
        .properties
        .iter()
        .any(|p| p.kind == PropertyKind::Reachability || matches!(p.dst, Target::Prefix(_)));
    let conn = need_conn.then(|| connectivity(net));
    let mut reach: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut weighted: BTreeMap<RouterId, Vec<u32>> = BTreeMap::new();
    let mut static_unsafe = Vec::new();
    for (i, p) in net.properties.iter().enumerate() {
        let Target::Router(d) = p.dst else {
            // Prefix destinations: BGP tasks below.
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
    let bgp = conn.as_ref().and_then(|c| bgp::slice(net, c));
    if let Some(b) = &bgp {
        tasks.extend(b.tasks.iter().enumerate().map(|(t, bt)| Task {
            kind: TaskKind::Bgp { task: t as u32 },
            instances: bt.instances.clone(),
        }));
    }
    Ok(Slice {
        tasks,
        static_unsafe,
        connectivity: conn,
        bgp,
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
}

/// A worker's context and buffers, reused across the tasks it runs.
struct Worker {
    ctx: Ctx,
    igp: IgpScratch,
    dag: LabelDag,
    fwd: FwdScratch,
    targets: Vec<u32>,
    bgp: BgpScratch,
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
            plan: IgpPlan::default(),
        }
    }
}

/// Corner checks and cover extraction for one instance (design.md, section 8).
fn finish_instance(
    ctx: &mut Ctx,
    instance: u32,
    viol: Bdd,
    opts: &Options,
    out: &mut TaskOutput,
) -> Result<(), Error> {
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
    .map_err(|e| Error::TooManyCubes {
        instance: instance as usize,
        limit: e.limit,
    })?;
    out.spans.push((instance, start, out.clauses.len() as u32));
    Ok(())
}

fn run_task(w: &mut Worker, env: &Env<'_>, task: &Task) -> Result<TaskOutput, Error> {
    let Worker {
        ctx,
        igp: scratch,
        dag,
        fwd,
        targets,
        bgp: bscratch,
        plan,
    } = w;
    ctx.reset();
    let net = env.net;
    // The connectivity and IGP tasks below hold no guard besides the run's own output while a
    // run is in progress, so their runs may collect garbage. A BGP task holds route guards and
    // cached label DAGs across its IGP runs and must not.
    let iopts = IgpOptions {
        ecmp: env.opts.ecmp,
        max_nodes: env.opts.max_bdd_nodes,
        collect: true,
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
            igp::run(ctx, &conn.graph, dest_comp, targets, &iopts, scratch, dag).map_err(|e| {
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
            })?;
            for &i in &task.instances {
                let src = conn.comp_of[net.properties[i as usize].src as usize];
                // Reachability: violated where the source's component is not settled.
                let viol = !dag.settled[src as usize];
                finish_instance(ctx, i, viol, env.opts, &mut out)?;
            }
        }
        TaskKind::Igp { dest } => {
            let graph = env.graph.as_ref().expect("IGP graph built for IGP tasks");
            let bc = env
                .blocks
                .as_ref()
                .expect("block-cut tree built for IGP tasks");
            // Restricted runs and static verdicts from the block-cut tree (`crate::blocks`).
            let props: Vec<(u32, cursor_model::Property)> = task
                .instances
                .iter()
                .map(|&i| (i, net.properties[i as usize]))
                .collect();
            plan_igp_task(bc, dest, &props, plan);
            for &(i, always) in &plan.decided {
                let viol = if always { Bdd::TRUE } else { Bdd::FALSE };
                finish_instance(ctx, i, viol, env.opts, &mut out)?;
            }
            for run in &plan.runs {
                // Every run starts from an empty manager; the task's counters add up.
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
                .map_err(|e| Error::TaskTooLarge {
                    what: format!("the IGP task towards {}", net.router_name(dest)),
                    limit: e.limit,
                })?;
                for &(i, p) in &run.items {
                    let viol = match p.kind {
                        PropertyKind::Reachability => !dag.settled[p.src as usize],
                        PropertyKind::Waypoint { via } => {
                            waypoint_violation(&mut ctx.mgr, dag, p.src, via, fwd)
                        }
                        PropertyKind::MultiPath { min_paths } => {
                            multipath_violation(&mut ctx.mgr, dag, p.src, min_paths, fwd)
                        }
                    };
                    finish_instance(ctx, i, viol, env.opts, &mut out)?;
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
            bscratch.begin_task(&benv);
            for &c in &bt.classes {
                let class = &sl.classes[c as usize];
                bgp::run_class(ctx, &benv, class, bscratch).map_err(too_large)?;
                for &i in &class.instances {
                    let p = net.properties[i as usize];
                    let viol =
                        bgp::violation(ctx, &benv, class, bscratch, &p).map_err(too_large)?;
                    finish_instance(ctx, i, viol, env.opts, &mut out)?;
                }
            }
            out.bgp_stats = bscratch.stats;
        }
    }
    out.stats = ctx.stats;
    Ok(out)
}

/// Computes the clauses of every property instance and the instances that are unsafe at a
/// corner (design.md, sections 8 and 10).
pub fn analyze(net: &Network, opts: &Options) -> Result<Analysis, Error> {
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
        graph,
        conn: sl.connectivity.as_ref(),
        bgp: sl.bgp.as_ref(),
        rmg,
    };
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
    let nu = net.num_updates();
    // Index of the first task (in task order) known to have failed. Tasks after it are
    // skipped: only the first failure in task order is reported, and every task before it
    // still runs, so the reported error does not depend on the thread count.
    let first_failed = AtomicUsize::new(usize::MAX);
    let results: Vec<Option<Result<TaskOutput, Error>>> = pool.install(|| {
        sl.tasks
            .par_iter()
            .enumerate()
            .with_max_len(1)
            .map(|(t, task)| {
                if t > first_failed.load(AtomicOrdering::Relaxed) {
                    return None;
                }
                let idx = rayon::current_thread_index().expect("inside the pool");
                // One worker per thread: the lock is never contended.
                let mut slot = workers[idx].lock().expect("worker lock poisoned");
                let w = slot.get_or_insert_with(|| Worker::new(nu));
                let r = run_task(w, &env, task);
                if r.is_err() {
                    first_failed.fetch_min(t, AtomicOrdering::Relaxed);
                }
                Some(r)
            })
            .collect()
    });
    stats.time_run = t1.elapsed();
    stats.threads = nthreads;
    stats.tasks = sl.tasks.len();
    for w in workers {
        if let Some(w) = w.into_inner().expect("worker lock poisoned") {
            let b = w.ctx.mgr.stats();
            stats.bdd_nodes_created += b.nodes_created;
            stats.peak_nodes = stats.peak_nodes.max(b.peak_nodes);
            stats.cache_lookups += b.cache_lookups;
            stats.cache_hits += b.cache_hits;
        }
    }

    let t2 = Instant::now();
    let mut outputs = Vec::with_capacity(results.len());
    for r in results {
        // The first failing task in task order, whatever the thread count. A skipped task
        // always follows a failed one.
        outputs.push(r.expect("a task is skipped only after a failed task")?);
    }
    let mut unsafe_instances = sl.static_unsafe;
    let mut spans: Vec<(u32, usize, u32, u32)> = Vec::new();
    let mut ts = TaskStats::default();
    let mut bs = BgpStats::default();
    for (t, o) in outputs.iter().enumerate() {
        ts.add(&o.stats);
        bs.add(&o.bgp_stats);
        unsafe_instances.extend_from_slice(&o.unsafe_instances);
        spans.extend(o.spans.iter().map(|&(i, s, e)| (i, t, s, e)));
    }
    unsafe_instances.sort_unstable();
    spans.sort_unstable();
    let total: usize = outputs.iter().map(|o| o.clauses.len()).sum();
    let lits: usize = outputs.iter().map(|o| o.clauses.num_lits()).sum();
    let mut clauses = ClauseDb::with_capacity(total, lits);
    for &(i, t, s, e) in &spans {
        let db = &outputs[t].clauses;
        for c in s..e {
            clauses.push(db.clause(c as usize), i);
        }
    }
    stats.labels = ts.labels;
    stats.heap_pushes = ts.heap_pushes;
    stats.pruned_pushes = ts.pruned_pushes;
    stats.cubes = ts.cubes;
    stats.bgp_classes = bs.classes;
    stats.bgp_collapsed_classes = bs.collapsed_classes;
    stats.rmg_nodes_visited = bs.nodes_visited;
    stats.bgp_pushes = bs.pushes;
    stats.bgp_candidates = bs.candidates;
    stats.bgp_sweeps = bs.sweeps;
    stats.bgp_cost_tiers = bs.cost_tiers;
    stats.bgp_igp_runs = bs.igp_runs;
    stats.clauses_raw = clauses.len();
    stats.time_merge = t2.elapsed();
    Ok(Analysis {
        clauses,
        unsafe_instances,
        stats,
    })
}

/// Computes an update order in which every intermediate configuration satisfies every property
/// instance (design.md, section 10, step 3).
pub fn synthesize(net: &Network, opts: &Options) -> Result<Output, Error> {
    let a = analyze(net, opts)?;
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
    let tl = Instant::now();
    let n = net.num_updates();
    let levels = match synthesize_levels(&clauses, n) {
        Ok(l) => l,
        Err(SynthError::Cycle {
            updates,
            clauses: cs,
        }) => {
            return Err(Error::NoStringentOrder {
                updates,
                clauses: cs.iter().map(|&c| clauses.clause(c).to_vec()).collect(),
                instances: cs.iter().map(|&c| clauses.provenance(c)).collect(),
            })
        }
        // Corner checks guarantee a positive and a negative literal in every clause, and
        // literals come from update ids of this network.
        Err(e) => panic!("clauses passed the corner checks but synthesis rejects them: {e}"),
    };
    stats.time_levels = tl.elapsed();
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
