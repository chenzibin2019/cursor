//! Symbolic Dijkstra over guarded link weights (design.md, section 7).
//!
//! For one destination `d` and every configuration state at once, [`run`] computes each node's
//! distance to `d` and its shortest-path next hops as a [`LabelDag`]. It replaces the
//! Bellman-Ford fixpoint of Alg. 3 (PropagateRoute, Alg. 1, and MergeRoute, Alg. 2, repeated
//! until nothing changes) and produces the same distances: projected onto one state it is plain
//! Dijkstra, and the guards record in which states each step happens.
//!
//! The executor only ever sees a [`Graph`]. [`Graph::from_network`] is the weighted IGP graph;
//! [`connectivity`] is a contracted graph for questions that only ask whether a node can reach
//! another.
//!
//! Before a run with targets on a dynamic graph, [`VarOrder::Boundary`] (the default) allocates
//! the variables of the updates the run is predicted to meet in the boundary order of
//! [`crate::order`], so that the guards are built under a static order chosen for the
//! destination; with [`VarOrder::FirstUse`], and in every run without targets, variables are
//! allocated as the run meets them. Runs without targets (the connectivity runs and the egress
//! selection of a BGP task, several destinations in one manager) were measured smaller under
//! first use (design.md, section 7, "Variable order").

use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::ops::Range;

use cursor_bdd::{Bdd, Visit};
use cursor_model::{Network, Presence, UpdateId};
use serde::Serialize;
use smallvec::SmallVec;

use crate::order::BoundaryOrder;
use crate::sym::Ctx;

/// "No link" / "no label" marker in heap items.
const NONE: u32 = u32::MAX;
/// Infinite concrete distance.
const INF: u64 = u64::MAX;

/// A directed link of a [`Graph`] with its weight per presence. Presences are pairwise exclusive;
/// in states covered by none of them the link does not exist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GLink {
    /// Tail node.
    pub from: u32,
    /// Head node.
    pub to: u32,
    /// Weight per presence.
    pub weights: SmallVec<[(u32, Presence); 2]>,
}

impl GLink {
    /// True if the link exists in every state: an `Always` weight, or `Before(u)` and `After(u)`
    /// weights for the same update.
    pub fn always_exists(&self) -> bool {
        let mut before = None;
        let mut after = None;
        for &(_, p) in &self.weights {
            match p {
                Presence::Always => return true,
                Presence::Before(u) => before = Some(u),
                Presence::After(u) => after = Some(u),
            }
        }
        before.is_some() && before == after
    }
}

/// Nodes `0..n` and directed links with guarded weights, with incoming and outgoing link lists
/// per node (ascending link id).
#[derive(Clone, Debug, Default)]
pub struct Graph {
    n: usize,
    links: Vec<GLink>,
    in_start: Vec<u32>,
    in_items: Vec<u32>,
    out_start: Vec<u32>,
    out_items: Vec<u32>,
    /// Per link: its largest weight if it exists in every state, otherwise 0.
    w_static_max: Vec<u32>,
    /// Per link: its smallest weight over all states in which it exists.
    w_min: Vec<u32>,
    /// Some link weight depends on an update.
    dynamic: bool,
}

/// Builds CSR rows from `(row, item)` pairs given in ascending item order.
pub(crate) fn csr(
    rows: usize,
    pairs: impl Iterator<Item = (u32, u32)> + Clone,
) -> (Vec<u32>, Vec<u32>) {
    let mut start = vec![0u32; rows + 1];
    for (r, _) in pairs.clone() {
        start[r as usize + 1] += 1;
    }
    for i in 0..rows {
        start[i + 1] += start[i];
    }
    let mut fill = start.clone();
    let mut items = vec![0u32; start[rows] as usize];
    for (r, x) in pairs {
        items[fill[r as usize] as usize] = x;
        fill[r as usize] += 1;
    }
    (start, items)
}

impl Graph {
    /// A graph on nodes `0..num_nodes` with these links (link ids are positions). Every link
    /// must have at least one weight and both endpoints below `num_nodes`.
    pub fn new(num_nodes: usize, links: Vec<GLink>) -> Graph {
        for (i, l) in links.iter().enumerate() {
            assert!(
                (l.from as usize) < num_nodes && (l.to as usize) < num_nodes,
                "link {i} has an endpoint outside the graph"
            );
            assert!(!l.weights.is_empty(), "link {i} has no weight");
        }
        let (in_start, in_items) = csr(
            num_nodes,
            links.iter().enumerate().map(|(i, l)| (l.to, i as u32)),
        );
        let (out_start, out_items) = csr(
            num_nodes,
            links.iter().enumerate().map(|(i, l)| (l.from, i as u32)),
        );
        let w_static_max = links
            .iter()
            .map(|l| {
                if l.always_exists() {
                    l.weights.iter().map(|w| w.0).max().unwrap_or(0)
                } else {
                    0
                }
            })
            .collect();
        let w_min = links
            .iter()
            .map(|l| l.weights.iter().map(|w| w.0).min().unwrap_or(u32::MAX))
            .collect();
        let dynamic = links
            .iter()
            .any(|l| l.weights.iter().any(|w| !w.1.is_always()));
        Graph {
            n: num_nodes,
            links,
            in_start,
            in_items,
            out_start,
            out_items,
            w_static_max,
            w_min,
            dynamic,
        }
    }

    /// The weighted IGP graph: nodes are routers, link ids are the network's.
    pub fn from_network(net: &Network) -> Graph {
        let links = net
            .links
            .iter()
            .map(|l| GLink {
                from: l.from,
                to: l.to,
                weights: l.weights.clone(),
            })
            .collect();
        Graph::new(net.num_routers(), links)
    }

    /// Number of nodes.
    pub fn num_nodes(&self) -> usize {
        self.n
    }

    /// Number of directed links.
    pub fn num_links(&self) -> usize {
        self.links.len()
    }

    /// Link `l`.
    pub fn link(&self, l: u32) -> &GLink {
        &self.links[l as usize]
    }

    /// All links, indexed by link id.
    pub fn links(&self) -> &[GLink] {
        &self.links
    }

    /// Links whose head is `node`, ascending.
    pub fn incoming(&self, node: u32) -> &[u32] {
        let n = node as usize;
        &self.in_items[self.in_start[n] as usize..self.in_start[n + 1] as usize]
    }

    /// Links whose tail is `node`, ascending.
    pub fn outgoing(&self, node: u32) -> &[u32] {
        let n = node as usize;
        &self.out_items[self.out_start[n] as usize..self.out_start[n + 1] as usize]
    }

    /// True if some link weight depends on an update.
    pub fn is_dynamic(&self) -> bool {
        self.dynamic
    }

    /// Makes `self` the *frozen view* of `base` for the updates in `keep` (indexed by update
    /// id; design.md, section 7, "Refinement of the update set"): every link of `base` with a
    /// weight entry guarded by an update outside `keep` becomes a static link with one weight
    /// entry, its smallest weight, present in every state; every other link is copied. Nodes,
    /// link ids and the incoming and outgoing lists are those of `base`. Reuses the
    /// allocations of `self`. Returns the number of frozen links.
    ///
    /// In every state, every link of the view weighs at most what it weighs in `base` (a link
    /// that does not exist weighs infinitely much), and exactly as much if it is not frozen.
    pub fn freeze_from(&mut self, base: &Graph, keep: &[bool]) -> usize {
        self.n = base.n;
        self.in_start.clone_from(&base.in_start);
        self.in_items.clone_from(&base.in_items);
        self.out_start.clone_from(&base.out_start);
        self.out_items.clone_from(&base.out_items);
        self.w_min.clone_from(&base.w_min);
        self.w_static_max.clone_from(&base.w_static_max);
        self.links.truncate(base.links.len());
        let mut frozen = 0;
        let mut dynamic = false;
        for (i, bl) in base.links.iter().enumerate() {
            if i == self.links.len() {
                self.links.push(GLink {
                    from: bl.from,
                    to: bl.to,
                    weights: SmallVec::new(),
                });
            }
            let link = &mut self.links[i];
            link.from = bl.from;
            link.to = bl.to;
            link.weights.clear();
            let outside = bl.weights.iter().any(|&(_, p)| {
                matches!(p, Presence::Before(u) | Presence::After(u) if !keep[u as usize])
            });
            if outside {
                frozen += 1;
                let w = base.w_min[i];
                link.weights.push((w, Presence::Always));
                self.w_static_max[i] = w;
            } else {
                link.weights.extend_from_slice(&bl.weights);
                dynamic |= bl.weights.iter().any(|w| !w.1.is_always());
            }
        }
        self.dynamic = dynamic;
        frozen
    }
}

/// The contracted reachability graph and the component of each router.
#[derive(Clone, Debug)]
pub struct Connectivity {
    /// One node per component; one link of weight 1 per directed link whose existence depends
    /// on an update and whose ends lie in different components.
    pub graph: Graph,
    /// Per router: its component (node of `graph`).
    pub comp_of: Vec<u32>,
    /// Number of components.
    pub num_comps: usize,
}

fn find(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        let p = parent[x as usize];
        parent[x as usize] = parent[p as usize];
        x = p;
    }
    x
}

/// The graph for questions that only ask whether a router can reach another (design.md,
/// section 7, "The graph it runs on").
///
/// Routers joined by links that exist in every state are contracted into one node (union-find);
/// every link whose existence depends on an update becomes a link of weight 1 between the two
/// components, with the same presences, and is dropped if both ends are in the same component.
/// Plain union-find is correct because link existence is symmetric in the model: `add_link` and
/// `remove_link` touch both directions with the same presence. Components are numbered by their
/// smallest router id.
pub fn connectivity(net: &Network) -> Connectivity {
    let n = net.num_routers();
    let mut parent: Vec<u32> = (0..n as u32).collect();
    for l in &net.links {
        if l.always_exists() {
            let a = find(&mut parent, l.from);
            let b = find(&mut parent, l.to);
            if a != b {
                let (lo, hi) = (a.min(b), a.max(b));
                parent[hi as usize] = lo;
            }
        }
    }
    let mut comp_of = vec![u32::MAX; n];
    let mut num_comps = 0usize;
    let mut root_comp = vec![u32::MAX; n];
    for r in 0..n as u32 {
        let root = find(&mut parent, r);
        if root_comp[root as usize] == u32::MAX {
            root_comp[root as usize] = num_comps as u32;
            num_comps += 1;
        }
        comp_of[r as usize] = root_comp[root as usize];
    }
    let links = net
        .links
        .iter()
        .filter(|l| !l.always_exists())
        .filter_map(|l| {
            let (a, b) = (comp_of[l.from as usize], comp_of[l.to as usize]);
            (a != b).then(|| GLink {
                from: a,
                to: b,
                weights: l.weights.iter().map(|&(_, p)| (1, p)).collect(),
            })
        })
        .collect();
    Connectivity {
        graph: Graph::new(num_comps, links),
        comp_of,
        num_comps,
    }
}

/// A label: in the states of `guard`, `node`'s distance to the destination is exactly `cost`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    /// The node.
    pub node: u32,
    /// Its distance to the destination in the states of `guard`.
    pub cost: u64,
    /// States in which this is the distance. Never FALSE.
    pub guard: Bdd,
    /// The label's next hops, a range of [`LabelDag::edges`].
    pub edges: Range<u32>,
}

/// A next hop: in the states of `guard` (a subset of the owning label's guard), forwarding over
/// `link` to the label `next` is a shortest path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LEdge {
    /// The directed link.
    pub link: u32,
    /// Index of the label of the link's head; always an earlier label.
    pub next: u32,
    /// States in which this next hop is used.
    pub guard: Bdd,
}

/// The result of [`run`]: distances and next hops for every state, as a DAG of labels.
#[derive(Clone, Debug, Default)]
pub struct LabelDag {
    /// The destination node.
    pub dest: u32,
    /// Labels in creation order: nondecreasing cost; `labels[0]` is `(dest, 0, TRUE)`.
    pub labels: Vec<Label>,
    /// Next hops; `next` always refers to an earlier label, so creation order is topological.
    pub edges: Vec<LEdge>,
    /// Label indices per node, ascending cost.
    pub by_node: Vec<SmallVec<[u32; 2]>>,
    /// Per node: the OR of its label guards, the states in which it reaches the destination.
    pub settled: Vec<Bdd>,
}

impl LabelDag {
    /// An empty DAG.
    pub fn new() -> LabelDag {
        LabelDag::default()
    }

    /// Empties the DAG for a run on `n` nodes towards `dest`, keeping allocations. Costs
    /// O(labels of the previous run) when `n` is unchanged.
    pub fn clear(&mut self, n: usize, dest: u32) {
        if self.by_node.len() == n && self.settled.len() == n {
            for l in &self.labels {
                self.by_node[l.node as usize].clear();
                self.settled[l.node as usize] = Bdd::FALSE;
            }
        } else {
            for v in &mut self.by_node {
                v.clear();
            }
            self.by_node.resize_with(n, SmallVec::new);
            self.settled.clear();
            self.settled.resize(n, Bdd::FALSE);
        }
        self.labels.clear();
        self.edges.clear();
        self.dest = dest;
    }

    /// The labels of `node`, ascending cost.
    pub fn labels_of(&self, node: u32) -> impl Iterator<Item = &Label> + '_ {
        self.by_node[node as usize]
            .iter()
            .map(move |&i| &self.labels[i as usize])
    }

    /// The next hops of label `i`.
    pub fn edges_of(&self, i: u32) -> &[LEdge] {
        let r = &self.labels[i as usize].edges;
        &self.edges[r.start as usize..r.end as usize]
    }

    /// Calls `visit` on every guard the DAG holds (labels, edges, `settled`), for a garbage
    /// collection that rewrites them in place.
    pub fn visit_guards(&mut self, visit: Visit<'_>) {
        for l in &mut self.labels {
            visit(&mut l.guard);
        }
        for e in &mut self.edges {
            visit(&mut e.guard);
        }
        for s in &mut self.settled {
            visit(s);
        }
    }
}

/// How [`run`] orders the BDD variables of the updates it meets (design.md, section 7,
/// "Variable order"). The guards are the same Boolean functions either way; only their size, and
/// with it the time and the node budget, depends on the order.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum VarOrder {
    /// A variable is allocated when the run first meets its update, and goes on top of the
    /// order (the kernel puts the newest variable on top).
    FirstUse,
    /// Before a run with targets, the updates it can meet are predicted from the cost bounds
    /// and their variables allocated in the boundary order of [`crate::order`], so that the
    /// destination's updates end up on top. Updates the prediction misses are allocated on
    /// first use. Only for runs with at least one target on graphs with a dynamic link, and
    /// at least two predicted updates without a variable; a run without targets allocates on
    /// first use, as with `FirstUse` (measured smaller there: design.md, section 7).
    #[default]
    Boundary,
}

/// Options of the IGP executor.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct IgpOptions {
    /// Keep every equal-cost next hop; otherwise one per state, the lowest link id.
    pub ecmp: bool,
    /// Node budget, checked once per label. With `collect` unset the run fails as soon as the
    /// manager holds more nodes than this. With `collect` set it garbage-collects first and
    /// fails only if the live nodes still take more than seven eighths of the budget (so that
    /// it does not thrash on collections that free almost nothing). Independently of this, the
    /// run fails when the manager has reached its hard node limit ([`Ctx::set_node_budget`]):
    /// checked once per label and when the run ends, so no label DAG is built from the
    /// meaningless guards of an overflowed manager.
    pub max_nodes: usize,
    /// The run may garbage-collect the manager when it is over budget. A collection keeps only
    /// what the run itself holds (its labels, edges, `settled` sets and queued items) and the
    /// context's literals, so set this only when the caller holds no other handle into the
    /// manager while the run is in progress.
    pub collect: bool,
    /// Order of the BDD variables the run allocates.
    pub order: VarOrder,
}

impl Default for IgpOptions {
    fn default() -> Self {
        IgpOptions {
            ecmp: true,
            max_nodes: usize::MAX,
            collect: false,
            order: VarOrder::default(),
        }
    }
}

/// The node budget was exceeded.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TaskTooLarge {
    /// Nodes in the manager when the run stopped (after the last collection).
    pub nodes: usize,
    /// The limit.
    pub limit: usize,
}

/// A queued item: `node` can reach the destination at `cost` over `link` to label `from`, in the
/// states of `guard`. Ordered by `(cost, node, seq)`, smallest first.
#[derive(Copy, Clone, Debug)]
struct Item {
    cost: u64,
    node: u32,
    seq: u64,
    link: u32,
    from: u32,
    guard: Bdd,
}

impl PartialEq for Item {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Item {}
impl PartialOrd for Item {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Item {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reversed: `BinaryHeap` is a max-heap.
        (other.cost, other.node, other.seq).cmp(&(self.cost, self.node, self.seq))
    }
}

/// Buffers of [`run`], reused between runs so that a warm run allocates nothing.
#[derive(Clone, Debug, Default)]
pub struct IgpScratch {
    heap: BinaryHeap<Item>,
    batch: Vec<Item>,
    /// Per node: largest cost a label may have (min of `hi` and the corridor limit).
    bound: Vec<u64>,
    /// Concrete distances of the current bounded Dijkstra.
    dist: Vec<u64>,
    /// Corridor limit per node, plus one.
    corr: Vec<u64>,
    /// Nodes whose `dist` was set by a bounded Dijkstra, to reset it.
    touched: Vec<u32>,
    plain: BinaryHeap<Reverse<(u64, u32)>>,
    is_target: Vec<bool>,
    /// Per node: inside the node set of [`run_within`]. All false between runs.
    mask: Vec<bool>,
    /// Concrete distance to the destination with every link at its smallest weight, for the
    /// prediction of the boundary order.
    lo: Vec<u64>,
    /// Per update: already an edge of the corridor graph. All false between runs.
    seen: Vec<bool>,
    /// Corridor graph of the boundary order: edges and the update of each.
    corridor_edges: Vec<(u32, u32)>,
    corridor_updates: Vec<UpdateId>,
    /// Vertex sequence and emission order of the boundary order.
    order: BoundaryOrder,
    /// The updates of the boundary order in allocation order (the last one ends on top).
    alloc: Vec<UpdateId>,
    /// Buffers of [`run_refined`].
    refine: RefineBufs,
}

impl IgpScratch {
    /// Empty buffers.
    pub fn new() -> IgpScratch {
        IgpScratch::default()
    }

    /// The updates the last [`run_refined`] kept (given variables in its last round), in the
    /// order they were added. For tests and measurements.
    pub fn refined_updates(&self) -> &[UpdateId] {
        &self.refine.kept
    }
}

/// Buffers of [`run_refined`] and the use test.
#[derive(Clone, Debug, Default)]
struct RefineBufs {
    /// Per update: in the kept set. All false between calls of [`run_refined`] once `kept` has
    /// been cleared.
    keep: Vec<bool>,
    /// The kept updates, in the order they were added.
    kept: Vec<UpdateId>,
    /// Per label: visited by the use test.
    visited: Vec<bool>,
    /// Labels still to visit.
    stack: Vec<u32>,
    /// The frozen view of the current round.
    view: Graph,
}

/// Largest number of rounds of [`run_refined`] that may add updates; after that it runs on the
/// base graph.
pub const MAX_REFINE_ROUNDS: u32 = 32;

/// Concrete Dijkstra towards `dest` over links that exist in every state, each at its largest
/// weight: `hi[x]`, an upper bound on `x`'s distance in every state. Writes into `out`.
fn static_upper_bound(
    g: &Graph,
    dest: u32,
    mask: Option<&[bool]>,
    out: &mut [u64],
    heap: &mut BinaryHeap<Reverse<(u64, u32)>>,
) {
    out.fill(INF);
    heap.clear();
    out[dest as usize] = 0;
    heap.push(Reverse((0, dest)));
    while let Some(Reverse((d, y))) = heap.pop() {
        if d > out[y as usize] {
            continue;
        }
        for &l in g.incoming(y) {
            let w = g.w_static_max[l as usize];
            if w == 0 {
                continue;
            }
            let x = g.links[l as usize].from;
            if mask.is_some_and(|m| !m[x as usize]) {
                continue;
            }
            let nd = d + u64::from(w);
            if nd < out[x as usize] {
                out[x as usize] = nd;
                heap.push(Reverse((nd, x)));
            }
        }
    }
}

/// Concrete Dijkstra from `src` over every link that exists in some state, at its smallest
/// weight (`lo_s` of the corridor rule), stopped beyond `limit`. `dist` must be all `INF` on
/// entry; the nodes it sets are recorded in `touched`, and `visit` sees each settled node with
/// its distance.
#[allow(clippy::too_many_arguments)]
fn lower_bound_from(
    g: &Graph,
    src: u32,
    mask: Option<&[bool]>,
    limit: u64,
    dist: &mut [u64],
    touched: &mut Vec<u32>,
    heap: &mut BinaryHeap<Reverse<(u64, u32)>>,
    mut visit: impl FnMut(u32, u64),
) {
    heap.clear();
    dist[src as usize] = 0;
    touched.push(src);
    heap.push(Reverse((0, src)));
    while let Some(Reverse((d, x))) = heap.pop() {
        if d > dist[x as usize] {
            continue;
        }
        visit(x, d);
        for &l in g.outgoing(x) {
            let y = g.links[l as usize].to;
            if mask.is_some_and(|m| !m[y as usize]) {
                continue;
            }
            let nd = d + u64::from(g.w_min[l as usize]);
            if nd > limit {
                continue;
            }
            if nd < dist[y as usize] {
                if dist[y as usize] == INF {
                    touched.push(y);
                }
                dist[y as usize] = nd;
                heap.push(Reverse((nd, y)));
            }
        }
    }
}

/// Concrete Dijkstra towards `dest` over every link that exists in some state, each at its
/// smallest weight: `lo[y]`, a lower bound on `y`'s distance in every state. Writes into `out`.
fn lower_bound_to(
    g: &Graph,
    dest: u32,
    mask: Option<&[bool]>,
    out: &mut [u64],
    heap: &mut BinaryHeap<Reverse<(u64, u32)>>,
) {
    out.fill(INF);
    heap.clear();
    out[dest as usize] = 0;
    heap.push(Reverse((0, dest)));
    while let Some(Reverse((d, y))) = heap.pop() {
        if d > out[y as usize] {
            continue;
        }
        for &l in g.incoming(y) {
            let x = g.links[l as usize].from;
            if mask.is_some_and(|m| !m[x as usize]) {
                continue;
            }
            let nd = d + u64::from(g.w_min[l as usize]);
            if nd < out[x as usize] {
                out[x as usize] = nd;
                heap.push(Reverse((nd, x)));
            }
        }
    }
}

/// Fills `scratch.alloc` with the boundary order of the variables (design.md, section 7,
/// "Variable order"), in allocation order: the first update ends up at the bottom of the BDD
/// order, the last on top. Needs `scratch.bound` from [`compute_bounds`] with the same
/// arguments. Only updates without a variable in `ctx` are included.
///
/// 1. Prediction: a weight entry `(w, p)` of a link `x -> y` (both ends in the node set) with
///    `p` not `Always` is predicted if `y` can get a label (`y` is `dest`, or
///    `lo[y] <= bound[y]`) and `lo[y] + w <= bound[x]`. This is the push rule of the run with
///    every cost replaced by its lower bound (a label of `y` has a cost of at least `lo[y]` and
///    at most `bound[y]`), so every update the run meets is predicted.
/// 2. Corridor graph: per predicted update, one edge between the ends of the first link (in
///    ascending link id, then weight entry) whose entry predicts it. An update on several links
///    is represented by its first link only; this is a heuristic, as is the whole order.
/// 3. [`BoundaryOrder::compute`] from `dest` gives the emission order, the destination's
///    updates first; it is reversed for allocation so that those end up on top.
fn plan_boundary_order(
    ctx: &Ctx,
    g: &Graph,
    dest: u32,
    mask: Option<&[bool]>,
    scratch: &mut IgpScratch,
) {
    let n = g.num_nodes();
    let IgpScratch {
        bound,
        plain,
        lo,
        seen,
        corridor_edges,
        corridor_updates,
        order,
        alloc,
        ..
    } = scratch;
    alloc.clear();
    corridor_edges.clear();
    corridor_updates.clear();
    lo.resize(n, INF);
    lower_bound_to(g, dest, mask, lo, plain);
    seen.resize(ctx.vars.num_updates(), false);
    let inside = |x: u32| mask.is_none_or(|m| m[x as usize]);
    for link in &g.links {
        let (x, y) = (link.from, link.to);
        // A self-loop never lies on a shortest path and has no place in the corridor graph.
        if x == y || !inside(x) || !inside(y) {
            continue;
        }
        let ly = lo[y as usize];
        if y != dest && (ly == INF || ly > bound[y as usize]) {
            // `y` gets no label, so nothing is pushed over this link.
            continue;
        }
        for &(w, p) in &link.weights {
            let u = match p {
                Presence::Always => continue,
                Presence::Before(u) | Presence::After(u) => u,
            };
            if ly + u64::from(w) > bound[x as usize] {
                continue;
            }
            if seen[u as usize] || ctx.vars.var_of(u).is_some() {
                continue;
            }
            seen[u as usize] = true;
            corridor_edges.push((x, y));
            corridor_updates.push(u);
        }
    }
    for &u in corridor_updates.iter() {
        seen[u as usize] = false;
    }
    let emitted = order.compute(n, corridor_edges, dest);
    alloc.extend(emitted.iter().rev().map(|&e| corridor_updates[e as usize]));
}

/// The updates a [`run`] towards `dest` with these targets and [`VarOrder::Boundary`] predicts
/// and allocates before it starts, in allocation order (the last one ends up on top of the BDD
/// order); updates that already have a variable in `ctx` are left out. The run skips the
/// allocation when this has fewer than two updates, and always when `targets` is empty (the
/// order is still computed here, for measurements). For tests and measurements.
pub fn boundary_order<'a>(
    ctx: &Ctx,
    g: &Graph,
    dest: u32,
    targets: &[u32],
    scratch: &'a mut IgpScratch,
) -> &'a [UpdateId] {
    assert!(
        (dest as usize) < g.num_nodes(),
        "destination outside the graph"
    );
    compute_bounds(g, dest, targets, None, scratch);
    plan_boundary_order(ctx, g, dest, None, scratch);
    &scratch.alloc
}

/// Fills `scratch.bound` (design.md, section 7): the upper bound `hi[x]`, tightened by the
/// corridor limit `T[x] = max over targets s of (hi[s] - lo_s[x])` when there are targets and
/// every target has a finite `hi`.
fn compute_bounds(
    g: &Graph,
    dest: u32,
    targets: &[u32],
    mask: Option<&[bool]>,
    scratch: &mut IgpScratch,
) {
    let n = g.num_nodes();
    let IgpScratch {
        bound,
        dist,
        corr,
        touched,
        plain,
        ..
    } = scratch;
    bound.resize(n, INF);
    static_upper_bound(g, dest, mask, bound, plain);
    if targets.is_empty() || targets.iter().any(|&s| bound[s as usize] == INF) {
        return;
    }
    dist.clear();
    dist.resize(n, INF);
    // `corr[x]` holds `T[x] + 1`; 0 means that no target can use `x` at all.
    corr.clear();
    corr.resize(n, 0);
    for &s in targets {
        let hs = bound[s as usize];
        touched.clear();
        // Nodes with `lo_s[x] > hi[s]` cannot lie on a shortest path from `s`: the search
        // stops there, so it stays inside the corridor of `s`.
        lower_bound_from(g, s, mask, hs, dist, touched, plain, |x, d| {
            let t = hs - d + 1;
            if t > corr[x as usize] {
                corr[x as usize] = t;
            }
        });
        for &x in touched.iter() {
            dist[x as usize] = INF;
        }
    }
    for x in 0..n {
        // Limit 0 prunes every push to `x`, since pushed costs are at least 1.
        let t = corr[x].saturating_sub(1);
        if t < bound[x] {
            bound[x] = t;
        }
    }
}

/// Garbage-collects the manager during a run. The roots are every handle the run still
/// holds: label, edge and `settled` guards and the guards of queued items (the context keeps its
/// own literals). Handles are rewritten in place; the heap order does not involve guards.
fn collect(ctx: &mut Ctx, out: &mut LabelDag, heap: &mut BinaryHeap<Item>) {
    let mut items = std::mem::take(heap).into_vec();
    ctx.gc(&mut |visit| {
        out.visit_guards(&mut *visit);
        for it in &mut items {
            visit(&mut it.guard);
        }
    });
    *heap = BinaryHeap::from(items);
}

/// Garbage-collects the manager keeping only `dag` (its label, edge and `settled` guards,
/// rewritten in place) and the context's literals. For a caller whose only other handles are
/// ones it no longer reads; every other handle becomes invalid.
pub fn collect_keeping(ctx: &mut Ctx, dag: &mut LabelDag) {
    ctx.gc(&mut |visit| dag.visit_guards(visit));
}

/// Symbolic Dijkstra towards `dest` (design.md, section 7, "Algorithm").
///
/// `targets` empty means every node; otherwise the run stops as soon as every target is settled
/// in every state, and pushes outside the corridor of the targets are pruned (only the labels
/// of the targets and of the nodes on their shortest paths are then complete). `scratch` and
/// `out` are reused between runs.
pub fn run(
    ctx: &mut Ctx,
    g: &Graph,
    dest: u32,
    targets: &[u32],
    opts: &IgpOptions,
    scratch: &mut IgpScratch,
    out: &mut LabelDag,
) -> Result<(), TaskTooLarge> {
    run_impl(ctx, g, dest, targets, None, opts, scratch, out)
}

/// [`run`] on the subgraph of `g` induced by `nodes`: links with an end outside `nodes` are
/// ignored, and nodes outside it get no label (`settled` FALSE).
///
/// `nodes` must contain `dest`. Node and link ids, and therefore the order of next hops and the
/// choice of the lowest link id without ECMP, are those of `g`. The labels are exactly those of
/// [`run`] on the induced subgraph with the same targets; for a node all of whose simple paths
/// to `dest` (in every state) stay inside `nodes`, they are those of [`run`] on `g` (see
/// [`crate::blocks`] for node sets with that property).
#[allow(clippy::too_many_arguments)]
pub fn run_within(
    ctx: &mut Ctx,
    g: &Graph,
    dest: u32,
    targets: &[u32],
    nodes: &[u32],
    opts: &IgpOptions,
    scratch: &mut IgpScratch,
    out: &mut LabelDag,
) -> Result<(), TaskTooLarge> {
    let n = g.num_nodes();
    let mut mask = std::mem::take(&mut scratch.mask);
    mask.resize(n, false);
    for &x in nodes {
        mask[x as usize] = true;
    }
    assert!(
        (dest as usize) < n && mask[dest as usize],
        "destination outside the node set"
    );
    let r = run_impl(ctx, g, dest, targets, Some(&mask), opts, scratch, out);
    for &x in nodes {
        mask[x as usize] = false;
    }
    scratch.mask = mask;
    r
}

/// The use test of [`run_refined`] (design.md, section 7, "Refinement of the update set"),
/// structural, no BDD operation: walks the label DAG from every label of every target (every
/// label when `targets` is empty), each label once, and for every edge visited adds to `keep`
/// (and appends to `kept`) every update of the weight entries of the edge's link in `base` that
/// is not in `keep` yet. Returns the number of updates added.
fn grow_keep(
    dag: &LabelDag,
    base: &Graph,
    targets: &[u32],
    keep: &mut [bool],
    kept: &mut Vec<UpdateId>,
    visited: &mut Vec<bool>,
    stack: &mut Vec<u32>,
) -> usize {
    let before = kept.len();
    let mut add = |l: u32| {
        for &(_, p) in &base.links[l as usize].weights {
            if let Presence::Before(u) | Presence::After(u) = p {
                if !keep[u as usize] {
                    keep[u as usize] = true;
                    kept.push(u);
                }
            }
        }
    };
    if targets.is_empty() {
        // Every label is a root, so every edge is visited.
        for e in &dag.edges {
            add(e.link);
        }
        return kept.len() - before;
    }
    visited.clear();
    visited.resize(dag.labels.len(), false);
    stack.clear();
    for &t in targets {
        for &i in &dag.by_node[t as usize] {
            if !visited[i as usize] {
                visited[i as usize] = true;
                stack.push(i);
            }
        }
    }
    while let Some(i) = stack.pop() {
        for e in dag.edges_of(i) {
            add(e.link);
            if !visited[e.next as usize] {
                visited[e.next as usize] = true;
                stack.push(e.next);
            }
        }
    }
    kept.len() - before
}

/// The updates of the links that the use test of [`run_refined`] visits in `dag` (the links
/// of the next hops reachable from the labels of `targets`, of every next hop when `targets`
/// is empty), looked up in `g`: ascending, without duplicates. For tests and measurements.
pub fn used_updates(
    dag: &LabelDag,
    g: &Graph,
    targets: &[u32],
    num_updates: usize,
) -> Vec<UpdateId> {
    let mut keep = vec![false; num_updates];
    let mut kept = Vec::new();
    grow_keep(
        dag,
        g,
        targets,
        &mut keep,
        &mut kept,
        &mut Vec::new(),
        &mut Vec::new(),
    );
    kept.sort_unstable();
    kept
}

/// Resets the context for the next round of a run, keeping its counters.
fn reset_keeping_stats(ctx: &mut Ctx) {
    let stats = ctx.stats;
    ctx.reset();
    ctx.stats = stats;
}

/// [`run`] or, with a node set, [`run_within`].
#[allow(clippy::too_many_arguments)]
fn run_on(
    ctx: &mut Ctx,
    g: &Graph,
    dest: u32,
    targets: &[u32],
    nodes: Option<&[u32]>,
    opts: &IgpOptions,
    scratch: &mut IgpScratch,
    out: &mut LabelDag,
) -> Result<(), TaskTooLarge> {
    match nodes {
        Some(nodes) => run_within(ctx, g, dest, targets, nodes, opts, scratch, out),
        None => run(ctx, g, dest, targets, opts, scratch, out),
    }
}

/// [`run`] (or, with `nodes`, [`run_within`]) with the update set refined (design.md,
/// section 7, "Refinement of the update set"). Returns the number of runs it made.
///
/// Starting from an empty set `keep`, each round runs the executor on the frozen view of `g`
/// ([`Graph::freeze_from`]): the links with an update outside `keep` are fixed at their
/// smallest weight and always present, so the run has variables only for the updates in
/// `keep`. The use test then walks the label DAG from the labels of the targets and adds the
/// updates of every link it passes in `g`. A round that adds nothing ends the loop: the labels
/// of the targets, their next hops and everything reachable from them through next hops are
/// then those of [`run`] on `g`, as the same Boolean functions (for which the guards of the
/// targets do not depend on the updates outside `keep`). Other labels, and `settled` of other
/// nodes, may differ. After [`MAX_REFINE_ROUNDS`] rounds that add updates the last round runs
/// on `g` itself.
///
/// The context is reset before every round (its counters are kept, and so is the node limit
/// of [`Ctx::set_node_budget`]), so the caller must hold no handle into it. A graph without a
/// dynamic link costs one run and no walk. Any round over the node budget fails the call.
#[allow(clippy::too_many_arguments)]
pub fn run_refined(
    ctx: &mut Ctx,
    g: &Graph,
    dest: u32,
    targets: &[u32],
    nodes: Option<&[u32]>,
    opts: &IgpOptions,
    scratch: &mut IgpScratch,
    out: &mut LabelDag,
) -> Result<u32, TaskTooLarge> {
    let mut rf = std::mem::take(&mut scratch.refine);
    let r = refine_loop(ctx, g, dest, targets, nodes, opts, scratch, &mut rf, out);
    scratch.refine = rf;
    r
}

#[allow(clippy::too_many_arguments)]
fn refine_loop(
    ctx: &mut Ctx,
    g: &Graph,
    dest: u32,
    targets: &[u32],
    nodes: Option<&[u32]>,
    opts: &IgpOptions,
    scratch: &mut IgpScratch,
    rf: &mut RefineBufs,
    out: &mut LabelDag,
) -> Result<u32, TaskTooLarge> {
    for &u in &rf.kept {
        rf.keep[u as usize] = false;
    }
    rf.kept.clear();
    rf.keep.resize(ctx.vars.num_updates(), false);
    if !g.is_dynamic() {
        reset_keeping_stats(ctx);
        run_on(ctx, g, dest, targets, nodes, opts, scratch, out)?;
        return Ok(1);
    }
    let mut rounds = 0u32;
    loop {
        rounds += 1;
        if rounds > MAX_REFINE_ROUNDS {
            // Safety valve: every update, which is the unrefined run.
            for link in &g.links {
                for &(_, p) in &link.weights {
                    if let Presence::Before(u) | Presence::After(u) = p {
                        if !rf.keep[u as usize] {
                            rf.keep[u as usize] = true;
                            rf.kept.push(u);
                        }
                    }
                }
            }
            reset_keeping_stats(ctx);
            run_on(ctx, g, dest, targets, nodes, opts, scratch, out)?;
            return Ok(rounds);
        }
        let frozen = rf.view.freeze_from(g, &rf.keep);
        reset_keeping_stats(ctx);
        if frozen == 0 {
            // Nothing left to freeze: the view is `g`, and the run is the unrefined one.
            run_on(ctx, g, dest, targets, nodes, opts, scratch, out)?;
            return Ok(rounds);
        }
        run_on(ctx, &rf.view, dest, targets, nodes, opts, scratch, out)?;
        let added = grow_keep(
            out,
            g,
            targets,
            &mut rf.keep,
            &mut rf.kept,
            &mut rf.visited,
            &mut rf.stack,
        );
        if added == 0 {
            return Ok(rounds);
        }
    }
}

/// The executor behind [`run`] and [`run_within`]; `mask` restricts it to an induced subgraph.
#[allow(clippy::too_many_arguments)]
fn run_impl(
    ctx: &mut Ctx,
    g: &Graph,
    dest: u32,
    targets: &[u32],
    mask: Option<&[bool]>,
    opts: &IgpOptions,
    scratch: &mut IgpScratch,
    out: &mut LabelDag,
) -> Result<(), TaskTooLarge> {
    let n = g.num_nodes();
    assert!((dest as usize) < n, "destination outside the graph");
    out.clear(n, dest);
    compute_bounds(g, dest, targets, mask, scratch);
    // Runs without targets allocate on first use (design.md, section 7, "Variable order").
    if opts.order == VarOrder::Boundary && !targets.is_empty() && g.is_dynamic() {
        plan_boundary_order(ctx, g, dest, mask, scratch);
        if scratch.alloc.len() >= 2 {
            for &u in &scratch.alloc {
                ctx.lit(u, true);
            }
        }
    }

    // Early exit bookkeeping: targets not yet settled in every state.
    let all = targets.is_empty();
    let mut remaining = if all {
        mask.map_or(n, |m| m.iter().filter(|&&b| b).count())
    } else {
        scratch.is_target.clear();
        scratch.is_target.resize(n, false);
        let mut k = 0;
        for &t in targets {
            assert!((t as usize) < n, "target outside the graph");
            if !scratch.is_target[t as usize] {
                scratch.is_target[t as usize] = true;
                k += 1;
            }
        }
        k
    };

    let IgpScratch {
        heap,
        batch,
        bound,
        is_target,
        ..
    } = scratch;
    heap.clear();
    let mut seq = 0u64;
    heap.push(Item {
        cost: 0,
        node: dest,
        seq,
        link: NONE,
        from: NONE,
        guard: Bdd::TRUE,
    });
    ctx.stats.heap_pushes += 1;

    while let Some(top) = heap.pop() {
        // The batch: every queued item with the smallest (cost, node).
        batch.clear();
        batch.push(top);
        while let Some(next) = heap.peek() {
            if next.cost != top.cost || next.node != top.node {
                break;
            }
            batch.push(heap.pop().expect("peeked"));
        }
        let (cost, node) = (top.cost, top.node);
        let settled_n = out.settled[node as usize];
        if settled_n.is_true() {
            continue;
        }
        // Ascending (link id, source label), so that without ECMP the lowest link id wins.
        // Items with the same link and source label (one per weight entry of equal weight)
        // become one edge.
        batch.sort_unstable_by_key(|it| (it.link, it.from));
        let mgr = &mut ctx.mgr;
        let mut new = Bdd::FALSE;
        let e0 = out.edges.len() as u32;
        let mut i = 0;
        while i < batch.len() {
            let (link, from) = (batch[i].link, batch[i].from);
            let mut gi = batch[i].guard;
            let mut j = i + 1;
            while j < batch.len() && batch[j].link == link && batch[j].from == from {
                gi = mgr.or(gi, batch[j].guard);
                j += 1;
            }
            i = j;
            // Where a smaller cost was found earlier, this item is not a shortest path.
            let mut gl = mgr.and_not(gi, settled_n);
            if !opts.ecmp {
                // One next hop per state: the lowest link id.
                gl = mgr.and_not(gl, new);
            }
            if gl.is_false() {
                continue;
            }
            if link != NONE {
                out.edges.push(LEdge {
                    link,
                    next: from,
                    guard: gl,
                });
            }
            new = mgr.or(new, gl);
        }
        if new.is_false() {
            continue;
        }
        let idx = out.labels.len() as u32;
        out.labels.push(Label {
            node,
            cost,
            guard: new,
            edges: e0..out.edges.len() as u32,
        });
        out.by_node[node as usize].push(idx);
        let settled = mgr.or(settled_n, new);
        out.settled[node as usize] = settled;
        ctx.stats.labels += 1;
        if mgr.overflowed() {
            // The hard node limit was reached: every guard since then is meaningless.
            return Err(TaskTooLarge {
                nodes: mgr.num_nodes(),
                limit: opts.max_nodes,
            });
        }
        if mgr.num_nodes() > opts.max_nodes {
            if !opts.collect {
                // The caller may hold handles a collection would not know about.
                return Err(TaskTooLarge {
                    nodes: mgr.num_nodes(),
                    limit: opts.max_nodes,
                });
            }
            // Over budget: collect the dead nodes (old `settled` versions, intermediate
            // results) and go on if enough is freed.
            collect(ctx, out, heap);
            // A collection that frees less than an eighth of the budget would be followed by
            // another one a few labels later: give up instead of thrashing.
            if ctx.mgr.num_nodes() > opts.max_nodes - opts.max_nodes / 8 {
                return Err(TaskTooLarge {
                    nodes: ctx.mgr.num_nodes(),
                    limit: opts.max_nodes,
                });
            }
        }
        // Handles may have been rewritten by a collection.
        let new = out.labels[idx as usize].guard;
        let settled = out.settled[node as usize];
        if settled.is_true() && (all || is_target[node as usize]) {
            remaining -= 1;
            if remaining == 0 {
                // Every label a target's shortest path can pass through has a smaller cost and
                // exists already.
                break;
            }
        }

        // PropagateRoute (Alg. 1) over every link x -> node, for each weight entry.
        for &l in g.incoming(node) {
            let link = &g.links[l as usize];
            let x = link.from;
            if mask.is_some_and(|m| !m[x as usize]) {
                continue;
            }
            if out.settled[x as usize].is_true() {
                continue;
            }
            for &(w, p) in &link.weights {
                let c = cost + u64::from(w);
                if c > bound[x as usize] {
                    // Upper-bound or corridor pruning: never x's minimum on a target's path.
                    ctx.stats.pruned_pushes += 1;
                    continue;
                }
                // Alg. 1, cases 1 to 3: the label's states split by the link's presence.
                let pg = ctx.presence(p);
                let mgr = &mut ctx.mgr;
                let gp = mgr.and(new, pg);
                if gp.is_false() {
                    continue;
                }
                // No `AND NOT settled[x]` here: the pop subtracts the then larger `settled[x]`
                // anyway, and a push-time subtraction against a large function costs far more
                // than the queue entries it saves (it dominated the run on grids).
                seq += 1;
                heap.push(Item {
                    cost: c,
                    node: x,
                    seq,
                    link: l,
                    from: idx,
                    guard: gp,
                });
                ctx.stats.heap_pushes += 1;
            }
        }
    }
    // Operations after the last label's check may have reached the hard node limit.
    if ctx.mgr.overflowed() {
        return Err(TaskTooLarge {
            nodes: ctx.mgr.num_nodes(),
            limit: opts.max_nodes,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(from: u32, to: u32, w: &[(u32, Presence)]) -> GLink {
        GLink {
            from,
            to,
            weights: w.iter().copied().collect(),
        }
    }

    /// Fig. 3: R1-R2 5 (u2: 1), R1-R3 20 (u1: 10), R2-R3 17; destination R1 (node 0).
    fn fig3() -> Graph {
        use Presence::*;
        let mut links = Vec::new();
        let mut both = |a: u32, b: u32, w: &[(u32, Presence)]| {
            links.push(link(a, b, w));
            links.push(link(b, a, w));
        };
        both(0, 1, &[(5, Before(1)), (1, After(1))]);
        both(0, 2, &[(20, Before(0)), (10, After(0))]);
        both(1, 2, &[(17, Always)]);
        Graph::new(3, links)
    }

    #[test]
    fn fig3_distances() {
        let g = fig3();
        let mut ctx = Ctx::new(2);
        let mut scratch = IgpScratch::new();
        let mut dag = LabelDag::new();
        run(
            &mut ctx,
            &g,
            0,
            &[],
            &IgpOptions::default(),
            &mut scratch,
            &mut dag,
        )
        .unwrap();
        let u1 = ctx.lit(0, true);
        let u2 = ctx.lit(1, true);
        let costs = |dag: &LabelDag, n: u32| -> Vec<(u64, Bdd)> {
            dag.labels_of(n).map(|l| (l.cost, l.guard)).collect()
        };
        assert_eq!(costs(&dag, 1), vec![(1, u2), (5, !u2)]);
        let m = ctx.mgr.and_not(u2, u1);
        let r = ctx.mgr.or(u1, u2);
        assert_eq!(costs(&dag, 2), vec![(10, u1), (18, m), (20, !r)]);
        assert!(dag.settled.iter().all(|s| s.is_true()));
        assert_eq!(dag.labels[0].cost, 0);
        assert_eq!(dag.labels[0].guard, Bdd::TRUE);
    }

    /// A ring of six nodes, each link changing weight with its own update, numbered so that
    /// the boundary order differs from the order of first use: destination 0, update `i` on
    /// link `{i, i + 1}`, the closing link `{5, 0}` with update 5.
    fn ring() -> Graph {
        use Presence::*;
        let mut links = Vec::new();
        for i in 0..6u32 {
            let j = (i + 1) % 6;
            let w = [(3, Before(i)), (1 + i % 2, After(i))];
            links.push(link(i, j, &w));
            links.push(link(j, i, &w));
        }
        Graph::new(6, links)
    }

    /// `(variable, update)` in allocation order after a run on `g` towards `dest`.
    fn allocation(
        g: &Graph,
        dest: u32,
        targets: &[u32],
        order: VarOrder,
    ) -> Vec<(cursor_bdd::Var, u32)> {
        let mut ctx = Ctx::new(6);
        let opts = IgpOptions {
            order,
            ..IgpOptions::default()
        };
        run(
            &mut ctx,
            g,
            dest,
            targets,
            &opts,
            &mut IgpScratch::new(),
            &mut LabelDag::new(),
        )
        .unwrap();
        ctx.vars.allocated().collect()
    }

    #[test]
    fn boundary_order_only_with_targets() {
        let g = ring();
        let first = allocation(&g, 0, &[], VarOrder::FirstUse);
        assert_eq!(first.len(), 6);
        // Without targets the boundary order is not applied: first use under either option.
        assert_eq!(allocation(&g, 0, &[], VarOrder::Boundary), first);
        // The order it would have given differs, so the equality above is not a coincidence.
        let mut scratch = IgpScratch::new();
        let predicted = boundary_order(&Ctx::new(6), &g, 0, &[], &mut scratch).to_vec();
        assert!(predicted.len() >= 2);
        let first_updates: Vec<u32> = first.iter().map(|&(_, u)| u).collect();
        assert_ne!(predicted[..], first_updates[..predicted.len()]);
        // With a target the predicted updates are allocated first, in the boundary order.
        for target in [2u32, 3] {
            let predicted = boundary_order(&Ctx::new(6), &g, 0, &[target], &mut scratch).to_vec();
            assert!(predicted.len() >= 2);
            let boundary = allocation(&g, 0, &[target], VarOrder::Boundary);
            let updates: Vec<u32> = boundary.iter().map(|&(_, u)| u).collect();
            assert_eq!(updates[..predicted.len()], predicted[..], "target {target}");
            let first = allocation(&g, 0, &[target], VarOrder::FirstUse);
            let first: Vec<u32> = first.iter().map(|&(_, u)| u).collect();
            assert_ne!(updates, first, "target {target}");
        }
    }

    #[test]
    fn warm_rerun_is_identical() {
        let g = fig3();
        let mut ctx = Ctx::new(2);
        let mut scratch = IgpScratch::new();
        let mut dag = LabelDag::new();
        let opts = IgpOptions::default();
        run(&mut ctx, &g, 2, &[0], &opts, &mut scratch, &mut dag).unwrap();
        let first = (dag.labels.clone(), dag.edges.clone());
        ctx.reset();
        run(&mut ctx, &g, 2, &[0], &opts, &mut scratch, &mut dag).unwrap();
        assert_eq!(first, (dag.labels.clone(), dag.edges.clone()));
    }

    #[test]
    fn node_budget() {
        let g = fig3();
        let mut ctx = Ctx::new(2);
        let opts = IgpOptions {
            ecmp: true,
            max_nodes: 1,
            collect: false,
            order: VarOrder::Boundary,
        };
        let r = run(
            &mut ctx,
            &g,
            0,
            &[],
            &opts,
            &mut IgpScratch::new(),
            &mut LabelDag::new(),
        );
        assert!(matches!(r, Err(TaskTooLarge { limit: 1, .. })));
    }

    /// `f` from `ctx`'s manager into `m`, where update `u` is variable `u`.
    fn export(
        ctx: &Ctx,
        f: Bdd,
        m: &mut cursor_bdd::Manager,
        memo: &mut std::collections::BTreeMap<Bdd, Bdd>,
    ) -> Bdd {
        if f.is_const() {
            return f;
        }
        if let Some(&r) = memo.get(&f) {
            return r;
        }
        let v = ctx.mgr.top_var(f).expect("not a constant");
        let (f0, f1) = ctx.mgr.cofactors(f, v);
        let r0 = export(ctx, f0, m, memo);
        let r1 = export(ctx, f1, m, memo);
        let u = ctx.vars.update_of(v).expect("an update variable");
        let x = m.lit(u, true);
        let r = m.ite(x, r1, r0);
        memo.insert(f, r);
        r
    }

    /// Per target: labels (cost, guard), `settled`, waypoint violation per `via`, "two paths".
    type Reading = (Vec<(u64, Bdd)>, Bdd, Vec<Bdd>, Bdd);

    /// What the pipeline reads from a run, per target, as functions in `m`: the labels
    /// (cost, guard), `settled`, the waypoint violation for every other node as `via`, and the
    /// violation of "two paths".
    fn readings(
        ctx: &mut Ctx,
        dag: &LabelDag,
        targets: &[u32],
        n: u32,
        m: &mut cursor_bdd::Manager,
    ) -> Vec<Reading> {
        use crate::fwd::{multipath_violation, waypoint_violation, FwdScratch};
        let mut fwd = FwdScratch::new();
        let mut out = Vec::new();
        for &t in targets {
            let mut memo = std::collections::BTreeMap::new();
            let labels = dag
                .labels_of(t)
                .map(|l| (l.cost, l.guard))
                .collect::<Vec<_>>()
                .into_iter()
                .map(|(c, g)| (c, export(ctx, g, m, &mut memo)))
                .collect();
            let settled = export(ctx, dag.settled[t as usize], m, &mut memo);
            let mut wps = Vec::new();
            for via in 0..n {
                let v = waypoint_violation(&mut ctx.mgr, dag, t, via, &mut fwd);
                wps.push(export(ctx, v, m, &mut memo));
            }
            let mp = multipath_violation(&mut ctx.mgr, dag, t, 2, &mut fwd);
            let mp = export(ctx, mp, m, &mut memo);
            out.push((labels, settled, wps, mp));
        }
        out
    }

    /// Runs `g` towards `dest` unrefined and refined, with and without ECMP, and checks that
    /// the targets read the same functions. Returns, per ECMP setting, the rounds and the
    /// updates with a variable in the last refined round.
    fn compare(
        g: &Graph,
        nu: usize,
        dest: u32,
        targets: &[u32],
        nodes: Option<&[u32]>,
    ) -> Vec<(u32, Vec<UpdateId>)> {
        let mut res = Vec::new();
        for ecmp in [true, false] {
            let opts = IgpOptions {
                ecmp,
                ..IgpOptions::default()
            };
            let mut m = cursor_bdd::Manager::new();
            for _ in 0..nu {
                m.new_var();
            }
            let mut scratch = IgpScratch::new();
            let mut ca = Ctx::new(nu);
            let mut da = LabelDag::new();
            run_on(
                &mut ca,
                g,
                dest,
                targets,
                nodes,
                &opts,
                &mut scratch,
                &mut da,
            )
            .unwrap();
            let mut cb = Ctx::new(nu);
            let mut db = LabelDag::new();
            let rounds = run_refined(
                &mut cb,
                g,
                dest,
                targets,
                nodes,
                &opts,
                &mut scratch,
                &mut db,
            )
            .unwrap();
            let n = g.num_nodes() as u32;
            let all: Vec<u32> = match nodes {
                _ if !targets.is_empty() => targets.to_vec(),
                Some(ns) => ns.to_vec(),
                None => (0..n).collect(),
            };
            let ra = readings(&mut ca, &da, &all, n, &mut m);
            let rb = readings(&mut cb, &db, &all, n, &mut m);
            assert_eq!(ra, rb, "ecmp {ecmp}");
            // The fixpoint: the use test on the last DAG adds nothing.
            let kept = scratch.refined_updates().to_vec();
            for u in used_updates(&db, g, targets, nu) {
                assert!(kept.contains(&u), "update {u} used but not kept");
            }
            let mut vars: Vec<UpdateId> = cb.vars.allocated().map(|(_, u)| u).collect();
            vars.sort_unstable();
            for u in &vars {
                assert!(kept.contains(u));
            }
            res.push((rounds, vars));
        }
        res
    }

    /// Node 3 reaches 0 over 1 (cost 2 or 3, update 2) or over 2 (cost at least 15, updates 0
    /// and 1): the second path is never shortest, so its updates never get a variable.
    #[test]
    fn refine_diamond() {
        use Presence::*;
        let g = Graph::new(
            4,
            vec![
                link(3, 1, &[(1, Always)]),
                link(1, 0, &[(1, Before(2)), (2, After(2))]),
                link(3, 2, &[(10, Before(0)), (5, After(0))]),
                link(2, 0, &[(10, Before(1)), (20, After(1))]),
            ],
        );
        for (rounds, vars) in compare(&g, 3, 0, &[3], None) {
            assert_eq!(rounds, 2);
            assert_eq!(vars, vec![2]);
        }
        // Without targets every node is served: node 2's own path needs updates 1.
        for (_, vars) in compare(&g, 3, 0, &[], None) {
            assert_eq!(vars, vec![1, 2]);
        }
    }

    /// Three paths from 4 to 0: over 1 (cost 2 or 11, update 0), over 2 (4 or 6, update 1),
    /// over 3 (5 or `c`, update 2). Each is used only once the one before is unfrozen, so the
    /// refinement takes four rounds. With `c = 6` the last two tie in some states.
    #[test]
    fn refine_needs_rounds() {
        use Presence::*;
        for c in [9, 5] {
            let g = Graph::new(
                5,
                vec![
                    link(4, 1, &[(1, Before(0)), (10, After(0))]),
                    link(1, 0, &[(1, Always)]),
                    link(4, 2, &[(5, Before(1)), (3, After(1))]),
                    link(2, 0, &[(1, Always)]),
                    link(4, 3, &[(4, Before(2)), (c, After(2))]),
                    link(3, 0, &[(1, Always)]),
                ],
            );
            for (rounds, vars) in compare(&g, 3, 0, &[4], None) {
                assert_eq!(rounds, 4, "c = {c}");
                assert_eq!(vars, vec![0, 1, 2]);
            }
        }
    }

    /// A node-set run: node 5 is outside the set, so the cheap path over it does not count;
    /// the link 4 -> 3 that only matters there never gets a variable.
    #[test]
    fn refine_within_node_set() {
        use Presence::*;
        let g = Graph::new(
            6,
            vec![
                link(4, 5, &[(1, Always)]),
                link(5, 0, &[(1, Before(0)), (2, After(0))]),
                link(4, 1, &[(2, Before(1)), (3, After(1))]),
                link(1, 0, &[(2, Always)]),
                link(4, 2, &[(3, Always)]),
                link(2, 0, &[(1, Before(2)), (4, After(2))]),
                link(4, 3, &[(9, Before(3)), (8, After(3))]),
                link(3, 0, &[(1, Always)]),
            ],
        );
        let nodes = [0, 1, 2, 3, 4];
        for (_, vars) in compare(&g, 4, 0, &[4], Some(&nodes)) {
            assert_eq!(vars, vec![1, 2]);
        }
        for (_, vars) in compare(&g, 4, 0, &[4], None) {
            assert_eq!(vars, vec![0]);
        }
        compare(&g, 4, 0, &[], Some(&nodes));
    }

    #[test]
    fn refine_static_graph_is_one_run() {
        let g = Graph::new(
            2,
            vec![
                link(0, 1, &[(1, Presence::Always)]),
                link(1, 0, &[(1, Presence::Always)]),
            ],
        );
        for (rounds, vars) in compare(&g, 0, 0, &[1], None) {
            assert_eq!((rounds, vars.len()), (1, 0));
        }
    }

    #[test]
    fn frozen_view() {
        use Presence::*;
        let g = fig3();
        let mut v = Graph::default();
        assert_eq!(v.freeze_from(&g, &[true, false]), 2);
        assert!(v.is_dynamic());
        assert_eq!(v.link(0).weights.as_slice(), &[(1, Always)]);
        assert_eq!(v.link(2), g.link(2));
        assert_eq!(v.incoming(1), g.incoming(1));
        assert_eq!(v.freeze_from(&g, &[false, false]), 4);
        assert!(!v.is_dynamic());
        assert_eq!(v.link(2).weights.as_slice(), &[(10, Always)]);
        assert_eq!(v.freeze_from(&g, &[true, true]), 0);
        assert_eq!(v.links(), g.links());
    }

    #[test]
    fn static_graph_has_one_label_per_node() {
        let links = vec![
            link(0, 1, &[(1, Presence::Always)]),
            link(1, 0, &[(1, Presence::Always)]),
            link(1, 2, &[(1, Presence::Always)]),
            link(2, 1, &[(1, Presence::Always)]),
            link(0, 2, &[(2, Presence::Always)]),
            link(2, 0, &[(2, Presence::Always)]),
        ];
        let g = Graph::new(3, links);
        let mut ctx = Ctx::new(0);
        let mut dag = LabelDag::new();
        run(
            &mut ctx,
            &g,
            0,
            &[],
            &IgpOptions::default(),
            &mut IgpScratch::new(),
            &mut dag,
        )
        .unwrap();
        assert_eq!(dag.labels.len(), 3);
        // Node 2 has two equal-cost next hops: directly (link 5) and through node 1 (link 3).
        let l2 = dag.by_node[2][0];
        let links: Vec<u32> = dag.edges_of(l2).iter().map(|e| e.link).collect();
        assert_eq!(links, vec![3, 5]);
        assert_eq!(ctx.mgr.num_vars(), 0);
    }
}
