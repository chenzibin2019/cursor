//! Brute force for tiny instances: concrete configurations, plain Dijkstra and concrete
//! property checks. Enumerating configuration states is allowed here and only here (design.md,
//! ground rule 1).

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use cursor_bdd::Bdd;
use cursor_core::igp::Graph;
use cursor_core::sym::Ctx;
use cursor_model::{Network, Presence, Property, PropertyKind, Target};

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
    let Target::Router(d) = prop.dst else {
        panic!("the brute force handles router destinations only")
    };
    debug_assert_eq!(g.num_nodes(), net.num_routers());
    let w = weights(g, applied);
    Forwarding::new(g, &w, d, ecmp).violated(g, prop)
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
