//! BGP over the Route Multiplexing Graph (design.md, section 9; the paper's section IV-C).
//!
//! **BiNode.** Every router `i` has two nodes: `dbest(i)`, the best route among those learned
//! over eBGP and from route-reflector clients, and `best(i)`, the router's best route. Session
//! facts become guarded edges between these nodes; the union over all configuration states is
//! the Route Multiplexing Graph ([`Rmg`]). It must be a DAG, and then the route at a node is
//! Eq. 6 of the paper: `f_sel` over all in-edges `j -> i` of `edge guard AND route at j`.
//!
//! Eq. 6 is evaluated here in push form: only nodes that receive something are visited, in
//! topological order, and a visited node pushes its selection along its out-edges. In a full
//! mesh a router with nothing to announce therefore costs nothing.
//!
//! `f_sel` is the nine-step ranking of design.md, section 9 ("Selection at a node of router
//! `i`"). Steps 1 to 6 are plain numbers; step 7 (the IGP cost to the egress) is the only one
//! that needs symbolic distances, and only between routes with different egress routers. The
//! selection therefore walks the candidates tier by tier (a tier: equal steps 1 to 6) and
//! expands a tier by the label DAGs towards its egress routers only when it has several.
//!
//! IGP information is computed on demand and cached per task: `reach(i, e)` from the contracted
//! connectivity graph (or statically), the weighted label DAG towards `e` over every router
//! only when a tier needs it; a waypoint or multi-path property reads that DAG if it exists and
//! otherwise one run with the task's property sources as targets.
//!
//! Nothing here evaluates a configuration state (design.md, ground rule 1).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};

use cursor_bdd::Bdd;
use cursor_model::{
    Network, PrefixId, Presence, Property, PropertyKind, RouteAttrs, RouterId, SessionKind, Target,
};

use crate::fwd::{multipath_violation, waypoint_violation, FwdScratch};
use crate::igp::{self, Connectivity, Graph, IgpOptions, IgpScratch, LabelDag, TaskTooLarge};
use crate::sym::{Cand, Ctx};

/// "None" marker for node, slot and list indices.
const NONE: u32 = u32::MAX;

/// The route id under which every external fact of a class is seeded in collapsed mode.
pub const COLLAPSED_ROUTE: u32 = 0;

/// The `dbest` node of router `r`.
#[inline]
pub fn dbest(r: RouterId) -> u32 {
    2 * r
}

/// The `best` node of router `r`.
#[inline]
pub fn best(r: RouterId) -> u32 {
    2 * r + 1
}

/// The router of an RMG node.
#[inline]
pub fn router_of(node: u32) -> RouterId {
    node >> 1
}

/// True for a `best` node, false for a `dbest` node.
#[inline]
pub fn is_best(node: u32) -> bool {
    node & 1 == 1
}

/// An edge of the [`Rmg`]: a route at the tail is offered to `to` in the states of `presence`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RmgEdge {
    /// The head node.
    pub to: u32,
    /// Presence of the session fact that creates the edge (`Always` for `dbest(i) -> best(i)`).
    pub presence: Presence,
    /// Step 1 of the ranking for what arrives over this edge: 0 into `dbest` nodes and over
    /// `dbest(i) -> best(i)`; 1 into `best(i)` from peers and route reflectors.
    pub class: u8,
}

/// The Route Multiplexing Graph (design.md, section 9): nodes `dbest(i) = 2i`, `best(i) = 2i + 1`,
/// out-edges in CSR form, and one topological order over all edges whatever their presence.
#[derive(Clone, Debug)]
pub struct Rmg {
    num_routers: usize,
    out_start: Vec<u32>,
    out: Vec<RmgEdge>,
    order: Vec<u32>,
    pos: Vec<u32>,
}

/// The RMG has a cycle: the paper's model needs a DAG. It happens when the client relation of
/// the two configurations taken together is cyclic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RmgCycle {
    /// The routers on one cycle, in edge direction, starting at the smallest id.
    pub routers: Vec<RouterId>,
}

impl Rmg {
    /// Builds the RMG of `net`, checks that it is acyclic (Kahn) and sorts it topologically
    /// (see [`Rmg::order`]).
    ///
    /// Edges, each with the presence of the session fact that creates it: `dbest(i) -> best(i)`
    /// always; a peer session `a`-`b` gives `dbest(a) -> best(b)` and `dbest(b) -> best(a)`; a
    /// client session (`b` a client of `a`) gives `best(a) -> best(b)` and
    /// `dbest(b) -> dbest(a)`. Out-edges of a node keep this creation order (routers ascending,
    /// then session facts in model order).
    pub fn new(net: &Network) -> Result<Rmg, RmgCycle> {
        let nr = net.num_routers();
        let nn = 2 * nr;
        let mut pairs: Vec<(u32, RmgEdge)> = Vec::with_capacity(nr + 2 * net.sessions.len());
        for r in 0..nr as u32 {
            pairs.push((
                dbest(r),
                RmgEdge {
                    to: best(r),
                    presence: Presence::Always,
                    class: 0,
                },
            ));
        }
        for s in &net.sessions {
            let p = s.presence;
            match s.kind {
                SessionKind::Peer => {
                    pairs.push((
                        dbest(s.a),
                        RmgEdge {
                            to: best(s.b),
                            presence: p,
                            class: 1,
                        },
                    ));
                    pairs.push((
                        dbest(s.b),
                        RmgEdge {
                            to: best(s.a),
                            presence: p,
                            class: 1,
                        },
                    ));
                }
                SessionKind::Client => {
                    // The reflector `a` sends its best route down to the client `b`; the client
                    // sends its `dbest` route up into the reflector's `dbest`.
                    pairs.push((
                        best(s.a),
                        RmgEdge {
                            to: best(s.b),
                            presence: p,
                            class: 1,
                        },
                    ));
                    pairs.push((
                        dbest(s.b),
                        RmgEdge {
                            to: dbest(s.a),
                            presence: p,
                            class: 0,
                        },
                    ));
                }
            }
        }
        let mut out_start = vec![0u32; nn + 1];
        for &(f, _) in &pairs {
            out_start[f as usize + 1] += 1;
        }
        for i in 0..nn {
            out_start[i + 1] += out_start[i];
        }
        let mut fill = out_start.clone();
        let mut out = vec![
            RmgEdge {
                to: 0,
                presence: Presence::Always,
                class: 0
            };
            pairs.len()
        ];
        for &(f, e) in &pairs {
            out[fill[f as usize] as usize] = e;
            fill[f as usize] += 1;
        }
        drop(pairs);

        // Kahn's algorithm decides whether the graph is a DAG and finds a cycle if not.
        let mut indeg = vec![0u32; nn];
        for e in &out {
            indeg[e.to as usize] += 1;
        }
        let mut ready: Vec<u32> = (0..nn as u32).filter(|&v| indeg[v as usize] == 0).collect();
        let mut done = 0;
        while let Some(v) = ready.pop() {
            done += 1;
            let v = v as usize;
            for e in &out[out_start[v] as usize..out_start[v + 1] as usize] {
                let d = &mut indeg[e.to as usize];
                *d -= 1;
                if *d == 0 {
                    ready.push(e.to);
                }
            }
        }
        if done < nn {
            return Err(RmgCycle {
                routers: find_cycle(nn, &out_start, &out, &indeg),
            });
        }
        let order = fanin_first_order(nn, &out_start, &out);
        let mut pos = vec![0u32; nn];
        for (p, &v) in order.iter().enumerate() {
            pos[v as usize] = p as u32;
        }
        Ok(Rmg {
            num_routers: nr,
            out_start,
            out,
            order,
            pos,
        })
    }

    /// Number of routers.
    pub fn num_routers(&self) -> usize {
        self.num_routers
    }

    /// Number of nodes (twice the number of routers).
    pub fn num_nodes(&self) -> usize {
        2 * self.num_routers
    }

    /// Number of edges.
    pub fn num_edges(&self) -> usize {
        self.out.len()
    }

    /// The out-edges of `node`.
    pub fn out_edges(&self, node: u32) -> &[RmgEdge] {
        let n = node as usize;
        &self.out[self.out_start[n] as usize..self.out_start[n + 1] as usize]
    }

    /// All nodes in a topological order in which every node directly follows the nodes it
    /// depends on (a depth-first postorder over in-edges): the visiting order of the
    /// propagation, and with it the order in which update variables are allocated.
    pub fn order(&self) -> &[u32] {
        &self.order
    }

    /// The position of `node` in [`Rmg::order`].
    pub fn position(&self, node: u32) -> u32 {
        self.pos[node as usize]
    }
}

/// A topological order of an acyclic RMG in which every node comes right after the nodes it
/// depends on: the postorder of a depth-first search over in-edges, roots in ascending id.
///
/// The order matters for the size of the guards, not for their meaning. Edge variables are
/// allocated when the edge's tail is visited, and the kernel puts every new variable above the
/// existing ones, so the visiting order is the variable order. Visiting a reflector right after
/// its clients puts the variables its route depends on next to the variables of its own
/// sessions. With a breadth-first (Kahn FIFO) order every reflector comes after all clients,
/// and the guard of a client in a multi-cluster migration needs a node per subset of
/// reflectors: exponential in the number of clusters.
fn fanin_first_order(nn: usize, out_start: &[u32], out: &[RmgEdge]) -> Vec<u32> {
    let mut in_start = vec![0u32; nn + 1];
    for e in out {
        in_start[e.to as usize + 1] += 1;
    }
    for i in 0..nn {
        in_start[i + 1] += in_start[i];
    }
    let mut fill = in_start.clone();
    let mut ins = vec![0u32; out.len()];
    for v in 0..nn {
        for e in &out[out_start[v] as usize..out_start[v + 1] as usize] {
            ins[fill[e.to as usize] as usize] = v as u32;
            fill[e.to as usize] += 1;
        }
    }
    let mut seen = vec![false; nn];
    let mut order = Vec::with_capacity(nn);
    let mut stack: Vec<(u32, u32)> = Vec::new();
    for root in 0..nn as u32 {
        if seen[root as usize] {
            continue;
        }
        seen[root as usize] = true;
        stack.push((root, in_start[root as usize]));
        while let Some(top) = stack.last_mut() {
            let (v, k) = *top;
            if k < in_start[v as usize + 1] {
                top.1 += 1;
                let u = ins[k as usize];
                if !seen[u as usize] {
                    seen[u as usize] = true;
                    stack.push((u, in_start[u as usize]));
                }
            } else {
                order.push(v);
                stack.pop();
            }
        }
    }
    order
}

/// One cycle among the nodes Kahn's algorithm could not order (`indeg > 0`), as routers.
fn find_cycle(nn: usize, out_start: &[u32], out: &[RmgEdge], indeg: &[u32]) -> Vec<RouterId> {
    // Every remaining node has a remaining predecessor; walking predecessors must repeat.
    let mut pred = vec![NONE; nn];
    for v in 0..nn {
        if indeg[v] == 0 {
            continue;
        }
        for e in &out[out_start[v] as usize..out_start[v + 1] as usize] {
            if indeg[e.to as usize] > 0 && pred[e.to as usize] == NONE {
                pred[e.to as usize] = v as u32;
            }
        }
    }
    let start = (0..nn).find(|&v| indeg[v] > 0).expect("a remaining node") as u32;
    let mut seen = vec![false; nn];
    let mut v = start;
    while !seen[v as usize] {
        seen[v as usize] = true;
        v = pred[v as usize];
    }
    // `v` is on the cycle; collect it backwards, then reverse into edge direction.
    let mut cyc = vec![v];
    let mut w = pred[v as usize];
    while w != v {
        cyc.push(w);
        w = pred[w as usize];
    }
    cyc.reverse();
    let mut routers: Vec<RouterId> = Vec::new();
    for &x in &cyc {
        let r = router_of(x);
        if !routers.contains(&r) {
            routers.push(r);
        }
    }
    let m = routers
        .iter()
        .enumerate()
        .min_by_key(|&(_, &r)| r)
        .map_or(0, |(i, _)| i);
    routers.rotate_left(m);
    routers
}

/// A route of a class: one external fact, identified inside the class by its position in
/// [`Class::routes`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Route {
    /// The egress router (where the route is learned over eBGP).
    pub egress: RouterId,
    /// Its attributes.
    pub attrs: RouteAttrs,
    /// When it is announced.
    pub presence: Presence,
}

/// Prefixes with identical sets of external facts, computed once (design.md, section 9,
/// "Routes, classes, tasks").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Class {
    /// The prefixes, ascending. Only prefixes that some property instance asks about.
    pub prefixes: Vec<PrefixId>,
    /// The common external facts, sorted by `(egress, attrs, presence)`. The position is the
    /// route index (step 9 of the ranking).
    pub routes: Vec<Route>,
    /// The distinct egress routers, ascending.
    pub egresses: Vec<RouterId>,
    /// The property instances towards these prefixes, ascending.
    pub instances: Vec<u32>,
    /// Collapsed mode: every instance is reachability and `reach` is TRUE for every pair, so
    /// only "has a route" is computed, with every fact seeded as [`COLLAPSED_ROUTE`].
    pub collapsed: bool,
}

/// Classes with the same egress routers: their IGP information is computed once, in one
/// manager.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BgpTask {
    /// The egress routers, ascending.
    pub egresses: Vec<RouterId>,
    /// Indices into [`BgpSlice::classes`], ascending.
    pub classes: Vec<u32>,
    /// The property instances of all its classes, ascending.
    pub instances: Vec<u32>,
}

/// How `reach(i, e)` is obtained (design.md, section 9, "IGP information").
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ReachMode {
    /// No update adds or removes a link and the static graph is connected: TRUE everywhere.
    AllTrue,
    /// No update adds or removes a link: a static component check.
    Static,
    /// Links are added or removed: `settled` of a run on the connectivity graph.
    Dynamic,
}

/// The BGP part of slicing: classes, tasks and the reachability mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BgpSlice {
    /// The classes, in order of their smallest prefix.
    pub classes: Vec<Class>,
    /// The tasks, ascending by egress set.
    pub tasks: Vec<BgpTask>,
    /// How reachability between routers is decided.
    pub reach: ReachMode,
}

impl BgpSlice {
    /// The class of `prefix`, if some instance asks about it.
    pub fn class_of(&self, prefix: PrefixId) -> Option<u32> {
        self.classes
            .iter()
            .position(|c| c.prefixes.binary_search(&prefix).is_ok())
            .map(|i| i as u32)
    }
}

/// Groups the prefix destinations of `net` into classes and tasks, from the model alone.
/// `conn` is the contracted connectivity graph of `net`. Returns `None` if no instance has a
/// prefix destination.
pub fn slice(net: &Network, conn: &Connectivity) -> Option<BgpSlice> {
    let reach = if net.links_change_existence() {
        ReachMode::Dynamic
    } else if conn.num_comps <= 1 {
        ReachMode::AllTrue
    } else {
        ReachMode::Static
    };
    let mut asked = vec![false; net.num_prefixes()];
    let mut any = false;
    for p in &net.properties {
        if let Target::Prefix(x) = p.dst {
            asked[x as usize] = true;
            any = true;
        }
    }
    if !any {
        return None;
    }
    let mut facts: Vec<Vec<Route>> = vec![Vec::new(); net.num_prefixes()];
    for e in &net.externals {
        if asked[e.prefix as usize] {
            facts[e.prefix as usize].push(Route {
                egress: e.router,
                attrs: e.attrs,
                presence: e.presence,
            });
        }
    }
    let mut by_key: BTreeMap<Vec<Route>, u32> = BTreeMap::new();
    let mut classes: Vec<Class> = Vec::new();
    let mut class_of = vec![NONE; net.num_prefixes()];
    for (p, mut routes) in facts.into_iter().enumerate() {
        if !asked[p] {
            continue;
        }
        routes.sort_unstable();
        let c = *by_key.entry(routes.clone()).or_insert_with(|| {
            let mut egresses: Vec<RouterId> = routes.iter().map(|r| r.egress).collect();
            egresses.dedup();
            classes.push(Class {
                prefixes: Vec::new(),
                routes,
                egresses,
                instances: Vec::new(),
                collapsed: false,
            });
            classes.len() as u32 - 1
        });
        classes[c as usize].prefixes.push(p as PrefixId);
        class_of[p] = c;
    }
    for (i, p) in net.properties.iter().enumerate() {
        if let Target::Prefix(x) = p.dst {
            classes[class_of[x as usize] as usize]
                .instances
                .push(i as u32);
        }
    }
    for c in &mut classes {
        c.collapsed = reach == ReachMode::AllTrue
            && c.instances
                .iter()
                .all(|&i| net.properties[i as usize].kind == PropertyKind::Reachability);
    }
    let mut by_egress: BTreeMap<Vec<RouterId>, Vec<u32>> = BTreeMap::new();
    for (i, c) in classes.iter().enumerate() {
        by_egress
            .entry(c.egresses.clone())
            .or_default()
            .push(i as u32);
    }
    let tasks = by_egress
        .into_iter()
        .map(|(egresses, cls)| {
            let mut instances: Vec<u32> = cls
                .iter()
                .flat_map(|&c| classes[c as usize].instances.iter().copied())
                .collect();
            instances.sort_unstable();
            BgpTask {
                egresses,
                classes: cls,
                instances,
            }
        })
        .collect();
    Some(BgpSlice {
        classes,
        tasks,
        reach,
    })
}

/// Read-only inputs of the BGP executor, shared by all tasks of one call.
#[derive(Copy, Clone)]
pub struct BgpEnv<'a> {
    /// The RMG.
    pub rmg: &'a Rmg,
    /// The weighted IGP graph.
    pub graph: &'a Graph,
    /// The contracted connectivity graph.
    pub conn: &'a Connectivity,
    /// How reachability is decided.
    pub reach: ReachMode,
    /// ECMP and the node budget, for the IGP runs and the propagation.
    pub igp: IgpOptions,
}

/// Work counters of the BGP executor.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct BgpStats {
    /// Classes propagated.
    pub classes: u64,
    /// Of those, in collapsed mode.
    pub collapsed_classes: u64,
    /// RMG nodes visited (nodes that received something).
    pub nodes_visited: u64,
    /// Inbox entries pushed along RMG edges (and seeds).
    pub pushes: u64,
    /// Candidates selected among, after merging equal `(route, class)` entries.
    pub candidates: u64,
    /// Selections with at least two candidates (guarded walks).
    pub sweeps: u64,
    /// Tiers with several egress routers, expanded by the label DAGs (step 7).
    pub cost_tiers: u64,
    /// IGP runs triggered: connectivity runs for `reach`, weighted runs for label DAGs.
    pub igp_runs: u64,
    /// Of the weighted runs, those for properties with the instance sources as targets
    /// ([`BgpScratch::set_property_targets`]).
    pub targeted_runs: u64,
}

impl BgpStats {
    /// Adds `o` to `self`.
    pub fn add(&mut self, o: &BgpStats) {
        self.classes += o.classes;
        self.collapsed_classes += o.collapsed_classes;
        self.nodes_visited += o.nodes_visited;
        self.pushes += o.pushes;
        self.candidates += o.candidates;
        self.sweeps += o.sweeps;
        self.cost_tiers += o.cost_tiers;
        self.igp_runs += o.igp_runs;
        self.targeted_runs += o.targeted_runs;
    }
}

/// IGP information of the current task, computed on demand (design.md, section 9).
#[derive(Clone, Debug, Default)]
struct IgpCache {
    /// Per component of the connectivity graph: slot in `reach_vals`, or `NONE`.
    reach_slot: Vec<u32>,
    reach_used: Vec<u32>,
    /// `num_comps` values per slot: `settled` of the run towards that component.
    reach_vals: Vec<Bdd>,
    /// Per router: index into `dags`, or `NONE`.
    dag_slot: Vec<u32>,
    dag_used: Vec<u32>,
    dags: Vec<LabelDag>,
    /// Per router: index into `pdags`, or `NONE`. Label DAGs for properties, run with
    /// `targets`; only used while no full DAG towards the same router exists.
    pdag_slot: Vec<u32>,
    pdag_used: Vec<u32>,
    pdags: Vec<LabelDag>,
    /// Sources of the task's waypoint and multi-path instances, sorted and deduplicated;
    /// empty: properties use the full DAGs.
    targets: Vec<u32>,
    igp: IgpScratch,
    tmp: LabelDag,
}

impl IgpCache {
    fn begin_task(&mut self, env: &BgpEnv<'_>) {
        for &c in &self.reach_used {
            self.reach_slot[c as usize] = NONE;
        }
        self.reach_used.clear();
        self.reach_vals.clear();
        self.reach_slot.resize(env.conn.num_comps, NONE);
        for &r in &self.dag_used {
            self.dag_slot[r as usize] = NONE;
        }
        self.dag_used.clear();
        self.dag_slot.resize(env.rmg.num_routers(), NONE);
        for &r in &self.pdag_used {
            self.pdag_slot[r as usize] = NONE;
        }
        self.pdag_used.clear();
        self.pdag_slot.resize(env.rmg.num_routers(), NONE);
        self.targets.clear();
    }

    /// `reach(i, e)`: the states in which `i` can reach `e` in the IGP.
    fn reach(
        &mut self,
        ctx: &mut Ctx,
        env: &BgpEnv<'_>,
        stats: &mut BgpStats,
        i: RouterId,
        e: RouterId,
    ) -> Result<Bdd, TaskTooLarge> {
        if i == e {
            return Ok(Bdd::TRUE);
        }
        let (ci, ce) = (env.conn.comp_of[i as usize], env.conn.comp_of[e as usize]);
        match env.reach {
            ReachMode::AllTrue => Ok(Bdd::TRUE),
            ReachMode::Static => Ok(if ci == ce { Bdd::TRUE } else { Bdd::FALSE }),
            ReachMode::Dynamic => {
                if ci == ce {
                    return Ok(Bdd::TRUE);
                }
                let nc = env.conn.num_comps;
                let mut slot = self.reach_slot[ce as usize];
                if slot == NONE {
                    igp::run(
                        ctx,
                        &env.conn.graph,
                        ce,
                        &[],
                        &env.igp,
                        &mut self.igp,
                        &mut self.tmp,
                    )?;
                    stats.igp_runs += 1;
                    slot = self.reach_used.len() as u32;
                    self.reach_used.push(ce);
                    self.reach_slot[ce as usize] = slot;
                    self.reach_vals.extend_from_slice(&self.tmp.settled[..nc]);
                }
                Ok(self.reach_vals[slot as usize * nc + ci as usize])
            }
        }
    }

    /// The weighted label DAG towards `e` (every router), computed on first use.
    fn ensure_dag(
        &mut self,
        ctx: &mut Ctx,
        env: &BgpEnv<'_>,
        stats: &mut BgpStats,
        e: RouterId,
    ) -> Result<u32, TaskTooLarge> {
        let slot = self.dag_slot[e as usize];
        if slot != NONE {
            return Ok(slot);
        }
        let slot = self.dag_used.len() as u32;
        if self.dags.len() <= slot as usize {
            self.dags.push(LabelDag::new());
        }
        igp::run(
            ctx,
            env.graph,
            e,
            &[],
            &env.igp,
            &mut self.igp,
            &mut self.dags[slot as usize],
        )?;
        stats.igp_runs += 1;
        self.dag_used.push(e);
        self.dag_slot[e as usize] = slot;
        Ok(slot)
    }

    fn dag(&self, slot: u32) -> &LabelDag {
        &self.dags[slot as usize]
    }

    /// The label DAG a waypoint or multi-path property of a source in `targets` reads towards
    /// `e`: the full DAG if the selection already built it; otherwise a run with `targets` as
    /// early-exit targets, built on first use. Without targets, the full DAG.
    ///
    /// A targeted run is complete for what the properties read (`igp::run`; design.md,
    /// section 7): every label on a shortest path from a target has a smaller cost than the
    /// target's labels, so it exists when the run stops, and its cost is within the corridor
    /// limit of its node, so none of its next hops was pruned. The dynamic programs of
    /// `crate::fwd` read only the labels of the source and the labels reachable from them
    /// through next hops.
    fn property_dag(
        &mut self,
        ctx: &mut Ctx,
        env: &BgpEnv<'_>,
        stats: &mut BgpStats,
        e: RouterId,
    ) -> Result<&LabelDag, TaskTooLarge> {
        if self.targets.is_empty() {
            let slot = self.ensure_dag(ctx, env, stats, e)?;
            return Ok(self.dag(slot));
        }
        let full = self.dag_slot[e as usize];
        if full != NONE {
            return Ok(self.dag(full));
        }
        let mut slot = self.pdag_slot[e as usize];
        if slot == NONE {
            slot = self.pdag_used.len() as u32;
            if self.pdags.len() <= slot as usize {
                self.pdags.push(LabelDag::new());
            }
            igp::run(
                ctx,
                env.graph,
                e,
                &self.targets,
                &env.igp,
                &mut self.igp,
                &mut self.pdags[slot as usize],
            )?;
            stats.igp_runs += 1;
            stats.targeted_runs += 1;
            self.pdag_used.push(e);
            self.pdag_slot[e as usize] = slot;
        }
        Ok(&self.pdags[slot as usize])
    }
}

/// An inbox entry: `route` offered in the states of `guard`, with step 1 of the ranking.
#[derive(Copy, Clone, Debug)]
struct InEntry {
    route: u32,
    class: u8,
    guard: Bdd,
    /// The next entry of the same node's inbox, or `NONE`.
    next: u32,
}

/// A candidate at a node after merging.
#[derive(Copy, Clone, Debug)]
struct Entry {
    route: u32,
    class: u8,
    guard: Bdd,
}

/// Steps 1 to 6 of the ranking: entries with equal values form a tier.
#[inline]
fn tier(routes: &[Route], i: RouterId, e: &Entry) -> (u8, u32, u32, u8, u32, bool) {
    let k = rank(routes, i, e);
    (k.0, k.1, k.2, k.3, k.4, k.5)
}

/// True if `reach(i, e)` is TRUE without running anything.
fn reach_is_static_true(env: &BgpEnv<'_>, i: RouterId, e: RouterId) -> bool {
    i == e
        || match env.reach {
            ReachMode::AllTrue => true,
            ReachMode::Static | ReachMode::Dynamic => {
                env.conn.comp_of[i as usize] == env.conn.comp_of[e as usize]
            }
        }
}

/// Steps 1 to 6 and 8, 9 of the ranking of `e` at router `i` (smaller is better); step 7 is
/// symbolic and handled by the tier walk.
#[inline]
fn rank(routes: &[Route], i: RouterId, e: &Entry) -> (u8, u32, u32, u8, u32, bool, u32, u32) {
    let r = &routes[e.route as usize];
    (
        e.class,
        u32::MAX - r.attrs.local_pref,
        r.attrs.as_path_len,
        r.attrs.origin,
        r.attrs.med,
        r.egress != i,
        r.egress,
        e.route,
    )
}

/// Buffers and per-task caches of the BGP executor, reused across tasks and classes. After
/// [`run_class`], [`BgpScratch::result`] gives the selection at every node.
#[derive(Clone, Debug, Default)]
pub struct BgpScratch {
    cache: IgpCache,
    /// Per node: equal to `epoch` if the node was touched by the current class.
    stamp: Vec<u32>,
    epoch: u32,
    inbox_head: Vec<u32>,
    inbox: Vec<InEntry>,
    /// Per node: its selection, a range of `res`.
    res_span: Vec<(u32, u32)>,
    res: Vec<(u32, Bdd)>,
    heap: BinaryHeap<Reverse<u32>>,
    cands: Vec<Entry>,
    lcands: Vec<Cand<(u64, u32, u32), u32>>,
    sel: Vec<(u32, Bdd)>,
    ors: Vec<Bdd>,
    fwd: FwdScratch,
    /// Counters since the last [`BgpScratch::begin_task`].
    pub stats: BgpStats,
}

impl BgpScratch {
    /// Empty buffers.
    pub fn new() -> BgpScratch {
        BgpScratch::default()
    }

    /// Prepares for a new task (in a freshly reset context): forgets the IGP cache and the
    /// property targets, and zeroes the counters.
    pub fn begin_task(&mut self, env: &BgpEnv<'_>) {
        self.cache.begin_task(env);
        self.stats = BgpStats::default();
        let nn = env.rmg.num_nodes();
        if self.stamp.len() != nn {
            self.stamp.clear();
            self.stamp.resize(nn, 0);
            self.inbox_head.resize(nn, NONE);
            self.res_span.resize(nn, (0, 0));
            self.epoch = 0;
        }
    }

    /// Declares the sources of the waypoint and multi-path instances that [`violation`] will be
    /// asked about in this task (after [`BgpScratch::begin_task`]). Their label DAGs are then
    /// run with these routers as early-exit targets instead of for every router, unless the
    /// selection already needed the full DAG towards the same egress. [`violation`] must only be
    /// called for such instances whose source is among `targets`. Empty (the default): every
    /// DAG covers all routers.
    pub fn set_property_targets(&mut self, targets: &[u32]) {
        self.cache.targets.clear();
        self.cache.targets.extend_from_slice(targets);
        self.cache.targets.sort_unstable();
        self.cache.targets.dedup();
    }

    /// The selection of the last [`run_class`] at `node`: `(route, guard)` with distinct routes
    /// ascending and disjoint guards. Empty if the node received nothing. In collapsed mode at
    /// most one entry, [`COLLAPSED_ROUTE`], whose guard is "has a route".
    pub fn result(&self, node: u32) -> &[(u32, Bdd)] {
        if self.stamp[node as usize] != self.epoch {
            return &[];
        }
        let (s, e) = self.res_span[node as usize];
        &self.res[s as usize..e as usize]
    }

    /// The states in which `node` has a route after the last [`run_class`].
    pub fn has_route(&self, ctx: &mut Ctx, node: u32) -> Bdd {
        let mut d = Bdd::FALSE;
        for &(_, g) in self.result(node) {
            d = ctx.mgr.or(d, g);
        }
        d
    }

    fn new_epoch(&mut self) {
        if self.epoch == u32::MAX {
            self.stamp.fill(0);
            self.epoch = 0;
        }
        self.epoch += 1;
        self.inbox.clear();
        self.res.clear();
        self.heap.clear();
    }

    fn push(&mut self, rmg: &Rmg, node: u32, route: u32, class: u8, guard: Bdd) {
        let n = node as usize;
        if self.stamp[n] != self.epoch {
            self.stamp[n] = self.epoch;
            self.inbox_head[n] = NONE;
            self.res_span[n] = (0, 0);
            self.heap.push(Reverse(rmg.position(node)));
        }
        let idx = self.inbox.len() as u32;
        self.inbox.push(InEntry {
            route,
            class,
            guard,
            next: self.inbox_head[n],
        });
        self.inbox_head[n] = idx;
        self.stats.pushes += 1;
    }
}

/// The OR of `gs` (emptied), combined pairwise as a balanced tree.
fn or_balanced(mgr: &mut cursor_bdd::Manager, gs: &mut Vec<Bdd>) -> Bdd {
    if gs.is_empty() {
        return Bdd::FALSE;
    }
    while gs.len() > 1 {
        let n = gs.len();
        let mut w = 0;
        let mut j = 0;
        while j < n {
            gs[w] = if j + 1 < n {
                mgr.or(gs[j], gs[j + 1])
            } else {
                gs[j]
            };
            w += 1;
            j += 2;
        }
        gs.truncate(w);
    }
    gs.pop().expect("one left")
}

/// Eq. 6 in push form for one class (design.md, section 9, "Propagation"): seeds `dbest(e)`
/// with each external route at `e`, visits the nodes that received something in topological
/// order, selects, and pushes the selection along the out-edges. The selections are then in
/// `s` ([`BgpScratch::result`]).
pub fn run_class(
    ctx: &mut Ctx,
    env: &BgpEnv<'_>,
    class: &Class,
    s: &mut BgpScratch,
) -> Result<(), TaskTooLarge> {
    let rmg = env.rmg;
    s.new_epoch();
    s.stats.classes += 1;
    if class.collapsed {
        s.stats.collapsed_classes += 1;
    }
    for (r, route) in class.routes.iter().enumerate() {
        let g = ctx.presence(route.presence);
        let id = if class.collapsed {
            COLLAPSED_ROUTE
        } else {
            r as u32
        };
        s.push(rmg, dbest(route.egress), id, 0, g);
    }
    while let Some(Reverse(p)) = s.heap.pop() {
        let v = rmg.order()[p as usize];
        let i = router_of(v);
        s.stats.nodes_visited += 1;

        // Gather the inbox; merge equal (route, class) entries.
        s.cands.clear();
        let mut k = s.inbox_head[v as usize];
        while k != NONE {
            let e = s.inbox[k as usize];
            s.cands.push(Entry {
                route: e.route,
                class: e.class,
                guard: e.guard,
            });
            k = e.next;
        }
        let routes = &class.routes;
        s.cands.sort_unstable_by_key(|a| rank(routes, i, a));
        // Equal (route, class) entries are adjacent. A full-mesh node receives one entry per
        // announcing neighbour; OR-ing them one by one would rebuild the growing accumulator
        // at every step, so they are OR-ed as a balanced tree. Once an entry is available in
        // every state and usable in every state, no later tier can win anything: the rest is
        // not even merged (at an egress, its own route makes everything it hears irrelevant).
        let mut w = 0;
        let mut j = 0;
        let mut cut = None;
        while j < s.cands.len() {
            let c = s.cands[j];
            let t = tier(routes, i, &c);
            if cut.is_some_and(|ct| ct != t) {
                break;
            }
            let mut k = j + 1;
            while k < s.cands.len() && s.cands[k].route == c.route && s.cands[k].class == c.class {
                k += 1;
            }
            let guard = if k == j + 1 {
                c.guard
            } else {
                s.ors.clear();
                s.ors.extend(s.cands[j..k].iter().map(|e| e.guard));
                or_balanced(&mut ctx.mgr, &mut s.ors)
            };
            s.cands[w] = Entry { guard, ..c };
            w += 1;
            j = k;
            if guard.is_true() && cut.is_none() {
                // Usable everywhere: the selection of `dbest(i)` at `best(i)` (class 0 there),
                // collapsed mode (reach is TRUE), or reach(i, egress) known to be TRUE.
                let e = routes[c.route as usize].egress;
                let usable = class.collapsed
                    || (is_best(v) && c.class == 0)
                    || reach_is_static_true(env, i, e);
                if usable {
                    cut = Some(t);
                }
            }
        }
        s.cands.truncate(w);
        s.stats.candidates += w as u64;
        if w > 1 {
            s.stats.sweeps += 1;
        }

        s.sel.clear();
        if class.collapsed {
            // Which route is selected cannot change whether there is one.
            let mut g = Bdd::FALSE;
            for c in &s.cands {
                g = ctx.mgr.or(g, c.guard);
            }
            if !g.is_false() {
                s.sel.push((COLLAPSED_ROUTE, g));
            }
        } else {
            select(ctx, env, s, routes, v)?;
        }

        // Store the selection, routes ascending, duplicates (a route won in two tiers) OR-ed.
        s.sel.sort_unstable_by_key(|x| x.0);
        let start = s.res.len() as u32;
        for j in 0..s.sel.len() {
            let (r, g) = s.sel[j];
            let len = s.res.len();
            if len as u32 > start && s.res[len - 1].0 == r {
                s.res[len - 1].1 = ctx.mgr.or(s.res[len - 1].1, g);
            } else {
                s.res.push((r, g));
            }
        }
        let end = s.res.len() as u32;
        s.res_span[v as usize] = (start, end);

        // Push along the out-edges, each guard restricted to the session's presence.
        if end > start {
            for e in rmg.out_edges(v) {
                let pg = ctx.presence(e.presence);
                for j in start..end {
                    let (r, g) = s.res[j as usize];
                    let g = ctx.mgr.and(g, pg);
                    if !g.is_false() {
                        s.push(rmg, e.to, r, e.class, g);
                    }
                }
            }
        }
        if ctx.mgr.overflowed() || ctx.mgr.num_nodes() > env.igp.max_nodes {
            return Err(TaskTooLarge {
                nodes: ctx.mgr.num_nodes(),
                limit: env.igp.max_nodes,
            });
        }
    }
    Ok(())
}

/// `f_sel` at node `v` over the merged, ranked candidates in `s.cands`; winners go to `s.sel`
/// (design.md, section 9, "Selection at a node of router `i`").
fn select(
    ctx: &mut Ctx,
    env: &BgpEnv<'_>,
    s: &mut BgpScratch,
    routes: &[Route],
    v: u32,
) -> Result<(), TaskTooLarge> {
    let i = router_of(v);
    let BgpScratch {
        cache,
        cands,
        lcands,
        sel,
        stats,
        ..
    } = s;
    let mut taken = Bdd::FALSE;
    let mut a = 0;
    if is_best(v) {
        // Class 0 at `best(i)` is exactly the selection of `dbest(i)`: disjoint guards, already
        // restricted to reachable egress routers. It wins wherever it exists.
        while a < cands.len() && cands[a].class == 0 {
            let c = cands[a];
            sel.push((c.route, c.guard));
            taken = ctx.mgr.or(taken, c.guard);
            a += 1;
        }
    }
    while a < cands.len() && !taken.is_true() {
        // The tier: equal steps 1 to 6.
        let t0 = tier(routes, i, &cands[a]);
        let mut b = a + 1;
        while b < cands.len() && tier(routes, i, &cands[b]) == t0 {
            b += 1;
        }
        let e0 = routes[cands[a].route as usize].egress;
        let e1 = routes[cands[b - 1].route as usize].egress;
        if e0 == e1 {
            // One egress: no cost needed; route index order.
            let r = cache.reach(ctx, env, stats, i, e0)?;
            for c in &cands[a..b] {
                let mut g = ctx.mgr.and(c.guard, r);
                if !taken.is_false() {
                    g = ctx.mgr.and_not(g, taken);
                }
                if g.is_false() {
                    continue;
                }
                sel.push((c.route, g));
                taken = ctx.mgr.or(taken, g);
                if taken.is_true() {
                    break;
                }
            }
        } else {
            // Several egress routers: step 7 decides. One candidate per (entry, label of `i`
            // towards the entry's egress), key (cost, egress, route); the label guards imply
            // reachability.
            stats.cost_tiers += 1;
            lcands.clear();
            for c in &cands[a..b] {
                let e = routes[c.route as usize].egress;
                let slot = cache.ensure_dag(ctx, env, stats, e)?;
                let dag = cache.dag(slot);
                for l in dag.labels_of(i) {
                    let g = ctx.mgr.and(c.guard, l.guard);
                    if !g.is_false() {
                        lcands.push(Cand {
                            key: (l.cost, e, c.route),
                            val: c.route,
                            guard: g,
                        });
                    }
                }
            }
            lcands.sort_unstable_by_key(|x| x.key);
            for c in lcands.iter() {
                let g = if taken.is_false() {
                    c.guard
                } else {
                    ctx.mgr.and_not(c.guard, taken)
                };
                if g.is_false() {
                    continue;
                }
                sel.push((c.val, g));
                taken = ctx.mgr.or(taken, g);
                if taken.is_true() {
                    break;
                }
            }
        }
        a = b;
    }
    Ok(())
}

/// The violation of a property instance with a prefix destination in `class`, after
/// [`run_class`] (design.md, section 9, "Properties for external destinations", Eq. 9).
///
/// - reachability: violated where `best(src)` selects no route;
/// - waypoint `via`: the OR over selected routes `r` of `selected(r) AND avoid(src)` in the
///   label DAG towards `egress(r)`; FALSE for a route whose egress is `via`, and when `src` is
///   `via`;
/// - multi-path `k`: the complement of the OR over selected routes of `selected(r) AND (src has
///   k paths to egress(r))`.
///
/// With property targets set ([`BgpScratch::set_property_targets`]), the source of a waypoint or
/// multi-path instance must be one of them.
pub fn violation(
    ctx: &mut Ctx,
    env: &BgpEnv<'_>,
    class: &Class,
    s: &mut BgpScratch,
    p: &Property,
) -> Result<Bdd, TaskTooLarge> {
    let src = p.src;
    let node = best(src);
    debug_assert!(
        p.kind == PropertyKind::Reachability
            || s.cache.targets.is_empty()
            || s.cache.targets.binary_search(&src).is_ok(),
        "source {src} is not a property target"
    );
    match p.kind {
        PropertyKind::Reachability => Ok(!s.has_route(ctx, node)),
        PropertyKind::Waypoint { via } => {
            assert!(!class.collapsed, "waypoint instance in a collapsed class");
            let mut viol = Bdd::FALSE;
            if src == via {
                return Ok(viol);
            }
            let (st, en) = if s.stamp[node as usize] == s.epoch {
                s.res_span[node as usize]
            } else {
                (0, 0)
            };
            for j in st..en {
                let (r, g) = s.res[j as usize];
                let e = class.routes[r as usize].egress;
                if e == via {
                    continue;
                }
                let t = if e == src {
                    // The path ends where it starts and misses `via`: `avoid` is TRUE.
                    g
                } else {
                    let dag = s.cache.property_dag(ctx, env, &mut s.stats, e)?;
                    let a = waypoint_violation(&mut ctx.mgr, dag, src, via, &mut s.fwd);
                    ctx.mgr.and(g, a)
                };
                viol = ctx.mgr.or(viol, t);
            }
            Ok(viol)
        }
        PropertyKind::MultiPath { min_paths } => {
            assert!(!class.collapsed, "multi-path instance in a collapsed class");
            let mut have = Bdd::FALSE;
            let (st, en) = if s.stamp[node as usize] == s.epoch {
                s.res_span[node as usize]
            } else {
                (0, 0)
            };
            for j in st..en {
                let (r, g) = s.res[j as usize];
                let e = class.routes[r as usize].egress;
                let dag = s.cache.property_dag(ctx, env, &mut s.stats, e)?;
                let m = multipath_violation(&mut ctx.mgr, dag, src, min_paths, &mut s.fwd);
                let t = ctx.mgr.and_not(g, m);
                have = ctx.mgr.or(have, t);
            }
            Ok(!have)
        }
    }
}

/// True if `p` is a waypoint instance whose waypoint announces a route of `class`, in any
/// configuration: the instances that [`egress_waypoint`] can read as "the source selects the
/// waypoint as egress" (`Options::egress_waypoints` of the pipeline). A static fact of the
/// class, decided without running anything.
pub fn waypoint_announces(class: &Class, p: &Property) -> bool {
    match p.kind {
        PropertyKind::Waypoint { via } => class.egresses.binary_search(&via).is_ok(),
        _ => false,
    }
}

/// The states in which the source of the waypoint instance `p` selects, after [`run_class`], a
/// route whose egress is not the waypoint: FALSE if `src` is `via`, otherwise the OR over the
/// selected routes `r` of `best(src)` with `egress(r) != via` of `selected(r)`. That is
/// [`violation`] without the `avoid` factor, so it contains the exact violation (each term
/// `selected(r) AND avoid` lies inside `selected(r)`, and the terms [`violation`] leaves out,
/// egress `via`, are left out here too). It is a function of the selection alone and reads no
/// label DAG; weight and link updates occur in it only where the selection itself depends on
/// them (the reachability of an egress, the IGP cost between routes that tie before it).
///
/// It is the violation of the egress reading of an instance whose waypoint announces a route
/// of the class ([`waypoint_announces`]), and the relaxed violation of the lazy pipeline
/// ([`relaxed_waypoint`]).
pub fn egress_waypoint(ctx: &mut Ctx, class: &Class, s: &BgpScratch, p: &Property) -> Bdd {
    let PropertyKind::Waypoint { via } = p.kind else {
        panic!("egress reading of an instance that is not a waypoint instance");
    };
    assert!(!class.collapsed, "waypoint instance in a collapsed class");
    let src = p.src;
    let mut viol = Bdd::FALSE;
    if src == via {
        return viol;
    }
    for &(r, g) in s.result(best(src)) {
        if class.routes[r as usize].egress != via {
            viol = ctx.mgr.or(viol, g);
        }
    }
    viol
}

/// The relaxed violation of a waypoint instance with a prefix destination, after
/// [`run_class`]: [`egress_waypoint`], which contains the exact violation and reads no label
/// DAG.
///
/// Returns `None` when nothing is gained: the instance is not a waypoint instance, `src` is
/// `via`, or every term is exact as it stands (its egress is `via`, where the term is FALSE, or
/// `src` itself, where `avoid` is TRUE), so that [`violation`] needs no label DAG.
pub fn relaxed_waypoint(ctx: &mut Ctx, class: &Class, s: &BgpScratch, p: &Property) -> Option<Bdd> {
    let PropertyKind::Waypoint { via } = p.kind else {
        return None;
    };
    let src = p.src;
    if src == via {
        return None;
    }
    let egress = |r: u32| class.routes[r as usize].egress;
    if !s
        .result(best(src))
        .iter()
        .any(|&(r, _)| egress(r) != via && egress(r) != src)
    {
        return None;
    }
    Some(egress_waypoint(ctx, class, s, p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cursor_model::spec::{Delta, Dst, ExternalSpec, LinkSpec, PropertySpec, UpdateSpec};
    use cursor_model::{SessionKind, Spec};

    fn line(n: usize) -> Spec {
        let names: Vec<String> = (0..n).map(|i| format!("R{i}")).collect();
        let mut s = Spec::new(names.clone());
        for i in 1..n {
            s.links.push(LinkSpec::new(&names[i - 1], &names[i], 1));
        }
        s
    }

    #[test]
    fn rmg_edges_and_order() {
        let mut s = line(3);
        s.ibgp
            .push(cursor_model::spec::SessionSpec::peer("R0", "R1"));
        s.ibgp
            .push(cursor_model::spec::SessionSpec::client("R1", "R2"));
        let net = Network::from_spec(&s).unwrap();
        let rmg = Rmg::new(&net).unwrap();
        assert_eq!(rmg.num_nodes(), 6);
        assert_eq!(rmg.num_edges(), 3 + 4);
        let tos: Vec<u32> = rmg.out_edges(dbest(2)).iter().map(|e| e.to).collect();
        assert_eq!(tos, vec![best(2), dbest(1)]);
        let tos: Vec<u32> = rmg.out_edges(best(1)).iter().map(|e| e.to).collect();
        assert_eq!(tos, vec![best(2)]);
        for v in 0..6u32 {
            for e in rmg.out_edges(v) {
                assert!(rmg.position(v) < rmg.position(e.to));
            }
        }
    }

    #[test]
    fn rmg_cycle_names_routers() {
        let mut s = line(3);
        s.ibgp
            .push(cursor_model::spec::SessionSpec::client("R0", "R1"));
        s.ibgp
            .push(cursor_model::spec::SessionSpec::peer("R1", "R2"));
        s.updates.push(UpdateSpec::new(
            "flip",
            vec![Delta::set_session("R1", "R0", SessionKind::Client)],
        ));
        let net = Network::from_spec(&s).unwrap();
        let err = Rmg::new(&net).unwrap_err();
        assert_eq!(err.routers, vec![0, 1]);
    }

    #[test]
    fn slicing_groups_identical_prefixes() {
        let mut s = line(3);
        s.external.push(ExternalSpec::new("R0", "a"));
        s.external.push(ExternalSpec::new("R0", "b"));
        s.external.push(ExternalSpec::new("R2", "c"));
        s.external.push(ExternalSpec::new("R2", "unused"));
        s.properties
            .push(PropertySpec::reachability("*", Dst::prefix("a")));
        s.properties
            .push(PropertySpec::reachability("R1", Dst::prefix("b")));
        s.properties
            .push(PropertySpec::waypoint("R1", Dst::prefix("c"), "R0"));
        let net = Network::from_spec(&s).unwrap();
        let conn = igp::connectivity(&net);
        let sl = slice(&net, &conn).unwrap();
        assert_eq!(sl.reach, ReachMode::AllTrue);
        assert_eq!(sl.classes.len(), 2);
        assert_eq!(sl.classes[0].prefixes, vec![0, 1]);
        assert_eq!(sl.classes[0].instances, vec![0, 1, 2, 3]);
        assert_eq!(sl.classes[1].instances, vec![4]);
        assert!(sl.classes[0].collapsed);
        assert!(!sl.classes[1].collapsed);
        assert_eq!(sl.tasks.len(), 2);
        assert_eq!(sl.tasks[0].egresses, vec![0]);
        assert_eq!(sl.class_of(3), None);
    }
}
