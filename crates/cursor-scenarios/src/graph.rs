//! Plain graph algorithms on the topology and its initial weights. These are the only analyses the
//! generators run (design.md, ground rule 1): they choose reflectors, clusters, sides and
//! waypoints, and never look at an intermediate configuration.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Undirected adjacency in CSR form. Each neighbour carries the index of its edge so that callers
/// can look up per-edge weights.
pub(crate) struct Adjacency {
    start: Vec<usize>,
    /// `(neighbour, edge index)`.
    nbrs: Vec<(u32, u32)>,
}

impl Adjacency {
    pub(crate) fn new(n: usize, edges: &[(u32, u32)]) -> Self {
        let mut start = vec![0usize; n + 1];
        for &(a, b) in edges {
            start[a as usize + 1] += 1;
            start[b as usize + 1] += 1;
        }
        for i in 0..n {
            start[i + 1] += start[i];
        }
        let mut fill = start.clone();
        let mut nbrs = vec![(0, 0); start[n]];
        for (e, &(a, b)) in edges.iter().enumerate() {
            nbrs[fill[a as usize]] = (b, e as u32);
            fill[a as usize] += 1;
            nbrs[fill[b as usize]] = (a, e as u32);
            fill[b as usize] += 1;
        }
        Adjacency { start, nbrs }
    }

    pub(crate) fn len(&self) -> usize {
        self.start.len() - 1
    }

    pub(crate) fn neighbours(&self, v: u32) -> &[(u32, u32)] {
        &self.nbrs[self.start[v as usize]..self.start[v as usize + 1]]
    }

    /// Hop distances from `src`; `None` for unreachable routers.
    pub(crate) fn bfs(&self, src: u32) -> Vec<Option<u32>> {
        self.bfs_within(src, |_| true)
    }

    /// Hop distances from `src` using only routers for which `allowed` holds.
    pub(crate) fn bfs_within(&self, src: u32, allowed: impl Fn(u32) -> bool) -> Vec<Option<u32>> {
        let mut dist = vec![None; self.len()];
        dist[src as usize] = Some(0);
        let mut queue = std::collections::VecDeque::from([src]);
        while let Some(v) = queue.pop_front() {
            let d = dist[v as usize].unwrap_or(0) + 1;
            for &(w, _) in self.neighbours(v) {
                if dist[w as usize].is_none() && allowed(w) {
                    dist[w as usize] = Some(d);
                    queue.push_back(w);
                }
            }
        }
        dist
    }

    /// For every router, the index into `sources` of its nearest source in hops, the lowest
    /// source index among equally near ones. `sources` must be ascending router ids, so the lowest
    /// index is the lowest router id.
    ///
    /// The set of nearest sources of `v` is the union of those of its BFS predecessors, so the
    /// minimum of the predecessors' answers is `v`'s answer; processing in BFS order makes every
    /// predecessor final before `v` is read. Assumes a connected graph.
    pub(crate) fn nearest_source(&self, sources: &[u32]) -> Vec<u32> {
        let n = self.len();
        let mut dist = vec![u32::MAX; n];
        let mut owner = vec![u32::MAX; n];
        let mut order = Vec::with_capacity(n);
        for (i, &s) in sources.iter().enumerate() {
            dist[s as usize] = 0;
            owner[s as usize] = i as u32;
            order.push(s);
        }
        let mut head = 0;
        while head < order.len() {
            let v = order[head];
            head += 1;
            for &(w, _) in self.neighbours(v) {
                if dist[w as usize] == u32::MAX {
                    dist[w as usize] = dist[v as usize] + 1;
                    order.push(w);
                }
                if dist[w as usize] == dist[v as usize] + 1 {
                    owner[w as usize] = owner[w as usize].min(owner[v as usize]);
                }
            }
        }
        owner
    }

    /// Dijkstra from `src` over symmetric per-edge `weights`, skipping `banned`. Costs are `u64`
    /// (design.md, ground rule 6).
    pub(crate) fn dijkstra(&self, src: u32, weights: &[u32], banned: Option<u32>) -> Vec<u64> {
        let mut dist = vec![u64::MAX; self.len()];
        dist[src as usize] = 0;
        let mut heap = BinaryHeap::from([Reverse((0u64, src))]);
        while let Some(Reverse((d, v))) = heap.pop() {
            if d > dist[v as usize] {
                continue;
            }
            for &(w, e) in self.neighbours(v) {
                if Some(w) == banned {
                    continue;
                }
                let nd = d + u64::from(weights[e as usize]);
                if nd < dist[w as usize] {
                    dist[w as usize] = nd;
                    heap.push(Reverse((nd, w)));
                }
            }
        }
        dist
    }

    /// The routers on every shortest path from `s` to `d` (both included), ordered from `d` back
    /// to `s`: the dominators of `d` in the shortest-path DAG rooted at `s`.
    ///
    /// Routers are processed in ascending distance (weights are at least 1, so DAG predecessors
    /// are strictly closer and already final); a router's immediate dominator is the meet of its
    /// DAG predecessors in the dominator tree built so far. Exact, with no path counting.
    pub(crate) fn shortest_path_dominators(&self, s: u32, d: u32, weights: &[u32]) -> Vec<u32> {
        let dist = self.dijkstra(s, weights, None);
        if dist[d as usize] == u64::MAX {
            return Vec::new();
        }
        let mut order: Vec<u32> = (0..self.len() as u32)
            .filter(|&v| dist[v as usize] <= dist[d as usize])
            .collect();
        order.sort_unstable_by_key(|&v| (dist[v as usize], v));
        let mut idom = vec![u32::MAX; self.len()];
        let mut depth = vec![0u32; self.len()];
        idom[s as usize] = s;
        for &v in &order[1..] {
            let mut meet: Option<u32> = None;
            for &(p, e) in self.neighbours(v) {
                let dp = dist[p as usize];
                if dp == u64::MAX || dp + u64::from(weights[e as usize]) != dist[v as usize] {
                    continue;
                }
                meet = Some(match meet {
                    None => p,
                    Some(mut a) => {
                        let mut b = p;
                        while a != b {
                            if depth[a as usize] >= depth[b as usize] {
                                a = idom[a as usize];
                            } else {
                                b = idom[b as usize];
                            }
                        }
                        a
                    }
                });
            }
            let m = meet.expect("a router closer than d has a DAG predecessor");
            idom[v as usize] = m;
            depth[v as usize] = depth[m as usize] + 1;
        }
        let mut chain = vec![d];
        let mut v = d;
        while v != s {
            v = idom[v as usize];
            chain.push(v);
        }
        chain
    }
}
