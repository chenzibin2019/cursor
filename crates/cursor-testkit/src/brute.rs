//! Brute force for tiny instances: concrete configurations, plain Dijkstra, a plain BiNode
//! evaluation (or [`PathVector`], in a network with eBGP sessions) and concrete property checks.
//! Enumerating configuration states is allowed here and only here (design.md, ground rule 1).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};

use cursor_bdd::Bdd;
use cursor_core::igp::Graph;
use cursor_core::sym::Ctx;
use cursor_model::{
    Network, PrefixId, Presence, Property, PropertyKind, RouterId, SessionKind, Target,
};

use crate::path_vector::PathVector;

/// Unreachable.
pub const INF: u64 = u64::MAX;

/// The assignment with bit `u` of `mask` as `v_u`.
pub fn assignment(num_updates: usize, mask: u64) -> Vec<bool> {
    (0..num_updates).map(|u| mask >> u & 1 == 1).collect()
}

/// The assignment in which exactly the first `k` updates of `seq` are applied.
pub fn prefix_assignment(num_updates: usize, seq: &[u32], k: usize) -> Vec<bool> {
    let mut a = vec![false; num_updates];
    for &u in &seq[..k] {
        a[u as usize] = true;
    }
    a
}

/// Evaluates a guard of `ctx` at the configuration state `applied` (indexed by update id).
pub fn eval(ctx: &Ctx, f: Bdd, applied: &[bool]) -> bool {
    ctx.mgr.eval(f, |v| {
        let u = ctx
            .vars
            .update_of(v)
            .expect("variable not allocated through the variable map");
        applied[u as usize]
    })
}

/// Whether a presence holds under `applied`.
pub fn present(p: Presence, applied: &[bool]) -> bool {
    match p {
        Presence::Always => true,
        Presence::Before(u) => !applied[u as usize],
        Presence::After(u) => applied[u as usize],
    }
}

/// The concrete weight of every link of `g` under `applied` (`None`: the link is absent).
pub fn weights(g: &Graph, applied: &[bool]) -> Vec<Option<u32>> {
    g.links()
        .iter()
        .map(|l| {
            let mut found = None;
            for &(w, p) in &l.weights {
                if present(p, applied) {
                    assert!(found.is_none(), "presences of one link overlap");
                    found = Some(w);
                }
            }
            found
        })
        .collect()
}

/// Plain Dijkstra: every node's distance to `dest` over the present links.
pub fn distances(g: &Graph, w: &[Option<u32>], dest: u32) -> Vec<u64> {
    let mut dist = vec![INF; g.num_nodes()];
    let mut heap = BinaryHeap::new();
    dist[dest as usize] = 0;
    heap.push(Reverse((0u64, dest)));
    while let Some(Reverse((d, y))) = heap.pop() {
        if d > dist[y as usize] {
            continue;
        }
        for &l in g.incoming(y) {
            let Some(wl) = w[l as usize] else { continue };
            let x = g.link(l).from;
            let nd = d + u64::from(wl);
            if nd < dist[x as usize] {
                dist[x as usize] = nd;
                heap.push(Reverse((nd, x)));
            }
        }
    }
    dist
}

/// Shortest-path next-hop links of `x` (ascending); with `ecmp` off only the lowest link id.
/// Empty for the destination and for nodes that cannot reach it.
pub fn next_hops(g: &Graph, w: &[Option<u32>], dist: &[u64], x: u32, ecmp: bool) -> Vec<u32> {
    let dx = dist[x as usize];
    if dx == 0 || dx == INF {
        return Vec::new();
    }
    let mut hops: Vec<u32> = g
        .outgoing(x)
        .iter()
        .copied()
        .filter(|&l| {
            let y = g.link(l).to;
            match w[l as usize] {
                Some(wl) => dist[y as usize] != INF && dist[y as usize] + u64::from(wl) == dx,
                None => false,
            }
        })
        .collect();
    if !ecmp {
        hops.truncate(1);
    }
    hops
}

/// Forwarding state towards one destination in one concrete configuration.
pub struct Forwarding {
    /// Distances to the destination.
    pub dist: Vec<u64>,
    /// Next-hop links per node.
    pub hops: Vec<Vec<u32>>,
    /// The destination.
    pub dest: u32,
}

impl Forwarding {
    /// Computes distances and next hops.
    pub fn new(g: &Graph, w: &[Option<u32>], dest: u32, ecmp: bool) -> Forwarding {
        let dist = distances(g, w, dest);
        let hops = (0..g.num_nodes() as u32)
            .map(|x| next_hops(g, w, &dist, x, ecmp))
            .collect();
        Forwarding { dist, hops, dest }
    }

    /// True if `x` reaches the destination.
    pub fn reaches(&self, x: u32) -> bool {
        self.dist[x as usize] != INF
    }

    /// True if some forwarding path from `x` reaches the destination without visiting `via`.
    pub fn some_path_avoids(&self, g: &Graph, x: u32, via: u32) -> bool {
        if x == via {
            return false;
        }
        if x == self.dest {
            return true;
        }
        self.hops[x as usize]
            .iter()
            .any(|&l| self.some_path_avoids(g, g.link(l).to, via))
    }

    /// Number of distinct forwarding paths from `x`, saturating at `cap`.
    pub fn paths(&self, g: &Graph, x: u32, cap: u64) -> u64 {
        if x == self.dest {
            return 1;
        }
        let mut n = 0u64;
        for &l in &self.hops[x as usize] {
            n = (n + self.paths(g, g.link(l).to, cap)).min(cap);
        }
        n
    }

    /// Whether `prop` (with a router destination equal to `self.dest`) is violated:
    /// reachability when there is no path; waypoint when the source reaches the destination
    /// and some shortest path misses `via`; multi-path `k` when there are fewer than `k`
    /// distinct shortest paths (zero when unreachable).
    pub fn violated(&self, g: &Graph, prop: &Property) -> bool {
        assert_eq!(
            prop.dst,
            Target::Router(self.dest),
            "property towards another destination"
        );
        let s = prop.src;
        match prop.kind {
            PropertyKind::Reachability => !self.reaches(s),
            PropertyKind::Waypoint { via } => {
                self.reaches(s) && via != self.dest && self.some_path_avoids(g, s, via)
            }
            PropertyKind::MultiPath { min_paths } => {
                self.paths(g, s, u64::from(min_paths)) < u64::from(min_paths)
            }
        }
    }
}

/// Whether property `prop` of `net` is violated in the configuration `applied`.
pub fn violated(net: &Network, g: &Graph, applied: &[bool], prop: &Property, ecmp: bool) -> bool {
    State::new(net, g, applied, ecmp).violated(prop)
}

/// One concrete configuration: link weights, and on demand the forwarding towards each router
/// and the BiNode selection or the eBGP routes for each prefix (all cached).
pub struct State<'a> {
    net: &'a Network,
    g: &'a Graph,
    applied: Vec<bool>,
    ecmp: bool,
    w: Vec<Option<u32>>,
    fwd: BTreeMap<u32, Forwarding>,
    bgp: BTreeMap<PrefixId, Vec<Option<u32>>>,
    ebgp: BTreeMap<PrefixId, PathVector>,
}

/// The ranking of design.md, section 9, on concrete numbers (smaller is better): class, local
/// preference (higher first), AS-path length, origin, MED, eBGP-learned here first, IGP cost,
/// egress id, then the fact itself as `(router, attributes, presence)` (the class order).
type ConcreteKey = (
    u8,
    u32,
    u32,
    u8,
    u32,
    bool,
    u64,
    RouterId,
    (RouterId, cursor_model::RouteAttrs, Presence),
);

impl<'a> State<'a> {
    /// The configuration `applied` (indexed by update id) of `net`; `g` is its IGP graph.
    pub fn new(net: &'a Network, g: &'a Graph, applied: &[bool], ecmp: bool) -> State<'a> {
        debug_assert_eq!(g.num_nodes(), net.num_routers());
        State {
            net,
            g,
            applied: applied.to_vec(),
            ecmp,
            w: weights(g, applied),
            fwd: BTreeMap::new(),
            bgp: BTreeMap::new(),
            ebgp: BTreeMap::new(),
        }
    }

    /// Distances and next hops towards router `d`.
    pub fn forwarding(&mut self, d: u32) -> &Forwarding {
        let (g, w, ecmp) = (self.g, &self.w, self.ecmp);
        self.fwd
            .entry(d)
            .or_insert_with(|| Forwarding::new(g, w, d, ecmp))
    }

    /// Plain BiNode for `prefix` (design.md, section 9, on one configuration): per RMG node
    /// (`dbest(i) = 2i`, `best(i) = 2i + 1`) the index into `net.externals` of the selected
    /// route, or `None`.
    ///
    /// The concrete graph has the edges of the present sessions; its nodes are visited in a
    /// topological order of that graph (Kahn). A node's candidates are the external routes of
    /// the prefix present at the router (at `dbest` only) and the selections of the tails of
    /// its in-edges, each with the edge's class; candidates whose egress the router cannot
    /// reach are dropped; the smallest key of the ranking of design.md, section 9, on concrete
    /// numbers wins (IGP cost as a distance, ties broken by the external fact itself).
    pub fn selection(&mut self, prefix: PrefixId) -> &[Option<u32>] {
        if !self.bgp.contains_key(&prefix) {
            let sel = self.binode(prefix);
            self.bgp.insert(prefix, sel);
        }
        &self.bgp[&prefix]
    }

    fn binode(&mut self, prefix: PrefixId) -> Vec<Option<u32>> {
        let net = self.net;
        let nr = net.num_routers();
        let nn = 2 * nr;
        // In-edges: (tail, class).
        let mut ins: Vec<Vec<(usize, u8)>> = vec![Vec::new(); nn];
        for r in 0..nr {
            ins[2 * r + 1].push((2 * r, 0));
        }
        for s in &net.sessions {
            if !present(s.presence, &self.applied) {
                continue;
            }
            let (a, b) = (s.a as usize, s.b as usize);
            match s.kind {
                SessionKind::Peer => {
                    ins[2 * b + 1].push((2 * a, 1));
                    ins[2 * a + 1].push((2 * b, 1));
                }
                SessionKind::Client => {
                    ins[2 * b + 1].push((2 * a + 1, 1));
                    ins[2 * a].push((2 * b, 0));
                }
            }
        }
        let mut outs: Vec<Vec<usize>> = vec![Vec::new(); nn];
        let mut indeg = vec![0usize; nn];
        for (v, l) in ins.iter().enumerate() {
            for &(u, _) in l {
                outs[u].push(v);
                indeg[v] += 1;
            }
        }
        let mut order: Vec<usize> = (0..nn).filter(|&v| indeg[v] == 0).collect();
        let mut head = 0;
        while head < order.len() {
            let v = order[head];
            head += 1;
            for &x in &outs[v] {
                indeg[x] -= 1;
                if indeg[x] == 0 {
                    order.push(x);
                }
            }
        }
        assert_eq!(order.len(), nn, "the concrete BiNode graph has a cycle");
        let egress_dist: BTreeMap<u32, Vec<u64>> = net
            .externals
            .iter()
            .filter(|e| e.prefix == prefix)
            .map(|e| e.router)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|e| (e, self.forwarding(e).dist.clone()))
            .collect();
        let mut sel: Vec<Option<u32>> = vec![None; nn];
        for &v in &order {
            let i = (v / 2) as RouterId;
            let mut best: Option<(ConcreteKey, u32)> = None;
            let mut offer = |f: u32, class: u8| {
                let e = &net.externals[f as usize];
                let d = egress_dist[&e.router][i as usize];
                if d == INF {
                    return;
                }
                let key: ConcreteKey = (
                    class,
                    u32::MAX - e.attrs.local_pref,
                    e.attrs.as_path_len,
                    e.attrs.origin,
                    e.attrs.med,
                    e.router != i,
                    d,
                    e.router,
                    (e.router, e.attrs, e.presence),
                );
                if best.as_ref().is_none_or(|b| key < b.0) {
                    best = Some((key, f));
                }
            };
            if v % 2 == 0 {
                for (f, e) in net.externals.iter().enumerate() {
                    if e.prefix == prefix && e.router == i && present(e.presence, &self.applied) {
                        offer(f as u32, 0);
                    }
                }
            }
            for &(u, class) in &ins[v] {
                if let Some(f) = sel[u] {
                    offer(f, class);
                }
            }
            sel[v] = best.map(|b| b.1);
        }
        sel
    }

    /// The routes to `prefix` over the eBGP sessions of this configuration.
    pub fn path_vector(&mut self, prefix: PrefixId) -> &PathVector {
        let (net, applied, ecmp) = (self.net, &self.applied, self.ecmp);
        self.ebgp
            .entry(prefix)
            .or_insert_with(|| PathVector::new(net, applied, prefix, ecmp))
    }

    /// Whether `prop` is violated in this configuration.
    ///
    /// Router destinations: see [`Forwarding::violated`]. Prefix destinations (Eq. 9): the
    /// route selected at `best(src)` with egress `e` is followed along the IGP towards `e`;
    /// reachability is violated without a route; waypoint `via` when there is a route,
    /// `via` is neither `src` nor `e`, and some forwarding path to `e` misses `via`; multi-path
    /// `k` when there is no route or fewer than `k` forwarding paths to `e`. With eBGP sessions
    /// the same is asked of the hop-by-hop paths of [`State::path_vector`].
    pub fn violated(&mut self, prop: &Property) -> bool {
        match prop.dst {
            Target::Router(d) => {
                let g = self.g;
                self.forwarding(d).violated(g, prop)
            }
            Target::Prefix(p) if !self.net.ebgp.is_empty() => {
                let s = prop.src;
                let routes = self.path_vector(p);
                match prop.kind {
                    PropertyKind::Reachability => routes.tables[s as usize].is_empty(),
                    PropertyKind::Waypoint { via } => routes.some_path_avoids(s, via),
                    PropertyKind::MultiPath { min_paths } => {
                        let k = u64::from(min_paths);
                        routes.paths(s, k) < k
                    }
                }
            }
            Target::Prefix(p) => {
                let s = prop.src;
                let chosen = self.selection(p)[2 * s as usize + 1];
                let Some(f) = chosen else {
                    // No route: reachability and multi-path are violated; a waypoint is not
                    // (as for router destinations, unreachable states are no waypoint
                    // violations).
                    return !matches!(prop.kind, PropertyKind::Waypoint { .. });
                };
                let e = self.net.externals[f as usize].router;
                let g = self.g;
                match prop.kind {
                    PropertyKind::Reachability => false,
                    PropertyKind::Waypoint { via } => {
                        via != s && via != e && self.forwarding(e).some_path_avoids(g, s, via)
                    }
                    PropertyKind::MultiPath { min_paths } => {
                        let k = u64::from(min_paths);
                        self.forwarding(e).paths(g, s, k) < k
                    }
                }
            }
        }
    }
}

/// Keeps only the property instances that hold in both the initial and the target
/// configuration.
pub fn keep_safe_at_corners(net: &Network, ecmp: bool) -> Network {
    let g = Graph::from_network(net);
    let n = net.num_updates();
    let lo = vec![false; n];
    let hi = vec![true; n];
    let mut out = net.clone();
    out.properties
        .retain(|p| !violated(net, &g, &lo, p, ecmp) && !violated(net, &g, &hi, p, ecmp));
    out
}

/// Exhaustive search (tiny instances only): is there an order of the updates in which every
/// configuration on the way is safe? Dynamic programming over the subsets of applied updates:
/// a set is reachable when it is safe and is the empty set or one update more than a reachable
/// set.
pub fn safe_order_exists(net: &Network, g: &Graph, ecmp: bool) -> bool {
    let n = net.num_updates();
    assert!(n < 26, "exhaustive search over 2^{n} configurations");
    let full = 1usize << n;
    let mut ok = vec![false; full];
    for m in 0..full {
        if m > 0 && !(0..n).any(|u| m >> u & 1 == 1 && ok[m & !(1 << u)]) {
            continue;
        }
        let a = assignment(n, m as u64);
        let mut st = State::new(net, g, &a, ecmp);
        ok[m] = !net.properties.iter().any(|p| st.violated(p));
    }
    ok[full - 1]
}
