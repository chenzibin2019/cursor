//! Biconnected components of the IGP graph, and the reductions they allow.
//!
//! The graph here is the undirected graph of every link that exists in some state. Its blocks
//! (maximal biconnected subgraphs) and articulation points form the block-cut tree. Every
//! simple path from `s` to `d`, in every state, stays inside the blocks on the tree path from
//! `s` to `d` (the *chain*) and passes through the articulation points between consecutive
//! chain blocks, in order: leaving the chain means entering a subtree of the block-cut tree
//! through one articulation point, and a simple path cannot come back through it. Shortest
//! paths are simple because weights are positive, so for a property with source `s` and
//! destination `d`:
//!
//! - every node outside the chain can be dropped from the run, in every state and for every
//!   property kind, also when links come and go ([`igp::run_within`] on the chain's nodes gives
//!   the same labels for `s` and for every node on its forwarding paths);
//! - a waypoint `via` that is `s`, `d` or an articulation point on the chain lies on every path,
//!   so the instance is never violated;
//! - when `via` lies in exactly one chain block `B`, entered at `a` and left at `b`, and no link
//!   of another chain block changes existence, the violation equals that of "waypoint `a -> b`
//!   via `via`" inside `B` alone. In every state the parts of the chain before and after `B` are
//!   connected, so `s` reaches `d` exactly when `a` reaches `b` inside `B`; a forwarding path
//!   from `s` is a shortest path, which is a concatenation of shortest paths between consecutive
//!   articulation points, and its part from `a` to `b` is a forwarding path from `a` towards
//!   `b` inside `B` (for a node `x` of `B` other than `b`, every path to `d` passes through `b`,
//!   so its next hops towards `d` are its next hops towards `b`, and they lead into `B`). The
//!   other parts cannot visit `via`;
//! - when `via` lies in no chain block and no chain link changes existence, `s` reaches `d` in
//!   every state and no path visits `via`: violated in every state.
//!
//! Nothing here looks at a configuration state: these are plain graph algorithms on the union
//! of all states' topologies (design.md, ground rule 1).
//!
//! [`igp::run_within`]: crate::igp::run_within

use std::collections::BTreeMap;

use cursor_model::{Property, PropertyKind};

use crate::igp::Graph;

/// "None" marker for node and block ids.
const NONE: u32 = u32::MAX;

/// The block-cut tree of a [`Graph`], over every link that exists in some state.
#[derive(Clone, Debug)]
pub struct BlockCut {
    /// Nodes of each block, ascending; `block_start` delimits them in `block_items`.
    block_start: Vec<u32>,
    block_items: Vec<u32>,
    /// Per block: some link with both ends in it does not exist in every state.
    block_dynamic: Vec<bool>,
    /// Per graph node: its tree node (its cut node if it is an articulation point, otherwise
    /// its block), or [`NONE`] for a node without links.
    tree_of: Vec<u32>,
    /// Per tree node (blocks first, then cut nodes): parent in its rooted tree, or [`NONE`].
    parent: Vec<u32>,
    /// Per tree node: depth in its rooted tree.
    depth: Vec<u32>,
    /// Per cut node (indexed from 0): its graph node.
    cut_vertex: Vec<u32>,
}

/// Where the chain from a source to a destination runs: its blocks in order from the source,
/// with the node where the path enters and leaves each of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chain {
    /// Blocks on the tree path, from the source's side.
    pub blocks: Vec<u32>,
    /// Per block: the articulation point towards the source, or the source itself.
    pub entry: Vec<u32>,
    /// Per block: the articulation point towards the destination, or the destination itself.
    pub exit: Vec<u32>,
}

/// What [`BlockCut::classify_waypoint`] decided about a waypoint instance.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WaypointReduction {
    /// Every path visits the waypoint: never violated.
    Never,
    /// The source reaches the destination in every state and no path visits the waypoint:
    /// violated in every state.
    Always,
    /// Equal to "waypoint `entry -> exit`" computed inside `block` alone.
    Within {
        /// The block holding the waypoint.
        block: u32,
        /// Where paths from the source enter it.
        entry: u32,
        /// Where they leave it towards the destination.
        exit: u32,
    },
    /// No shortcut: run on the chain's nodes.
    Chain,
}

impl BlockCut {
    /// Blocks, articulation points and the rooted block-cut forest of `g` (iterative Tarjan,
    /// so a long chain of nodes cannot overflow the stack). Link directions are ignored, and
    /// so are presences: a link that exists in some state is an edge.
    pub fn new(g: &Graph) -> BlockCut {
        let n = g.num_nodes();
        // Simple undirected adjacency: one edge per unordered pair of linked nodes.
        let mut pairs: Vec<(u32, u32)> = g
            .links()
            .iter()
            .filter(|l| l.from != l.to)
            .map(|l| (l.from.min(l.to), l.from.max(l.to)))
            .collect();
        pairs.sort_unstable();
        pairs.dedup();
        let mut adj_start = vec![0u32; n + 1];
        for &(a, b) in &pairs {
            adj_start[a as usize + 1] += 1;
            adj_start[b as usize + 1] += 1;
        }
        for i in 0..n {
            adj_start[i + 1] += adj_start[i];
        }
        // (neighbour, edge id) per adjacency slot.
        let mut adj = vec![(0u32, 0u32); adj_start[n] as usize];
        let mut fill = adj_start.clone();
        for (e, &(a, b)) in pairs.iter().enumerate() {
            adj[fill[a as usize] as usize] = (b, e as u32);
            fill[a as usize] += 1;
            adj[fill[b as usize] as usize] = (a, e as u32);
            fill[b as usize] += 1;
        }

        // Tarjan's biconnected components with an explicit stack of (node, next slot).
        let mut disc = vec![NONE; n];
        let mut low = vec![0u32; n];
        let mut edge_block = vec![NONE; pairs.len()];
        let mut edge_stack: Vec<u32> = Vec::new();
        let mut stack: Vec<(u32, u32, u32)> = Vec::new(); // (node, slot, edge from parent)
        let mut time = 0u32;
        let mut nblocks = 0u32;
        for root in 0..n as u32 {
            if disc[root as usize] != NONE {
                continue;
            }
            disc[root as usize] = time;
            low[root as usize] = time;
            time += 1;
            stack.push((root, adj_start[root as usize], NONE));
            while let Some(&mut (v, ref mut slot, pe)) = stack.last_mut() {
                if *slot < adj_start[v as usize + 1] {
                    let (w, e) = adj[*slot as usize];
                    *slot += 1;
                    if e == pe {
                        continue;
                    }
                    if disc[w as usize] == NONE {
                        edge_stack.push(e);
                        disc[w as usize] = time;
                        low[w as usize] = time;
                        time += 1;
                        stack.push((w, adj_start[w as usize], e));
                    } else if disc[w as usize] < disc[v as usize] {
                        // Back edge to an ancestor.
                        edge_stack.push(e);
                        low[v as usize] = low[v as usize].min(disc[w as usize]);
                    }
                } else {
                    stack.pop();
                    if let Some(&(u, _, _)) = stack.last() {
                        low[u as usize] = low[u as usize].min(low[v as usize]);
                        if low[v as usize] >= disc[u as usize] {
                            // `u` separates the subtree of `v`: the edges above `pe` on the
                            // stack form one block.
                            loop {
                                let f = edge_stack.pop().expect("block edges on the stack");
                                edge_block[f as usize] = nblocks;
                                if f == pe {
                                    break;
                                }
                            }
                            nblocks += 1;
                        }
                    }
                }
            }
        }
        let nb = nblocks as usize;

        // Nodes per block, ascending.
        let mut members: Vec<(u32, u32)> = Vec::with_capacity(2 * pairs.len());
        for (e, &(a, b)) in pairs.iter().enumerate() {
            let bl = edge_block[e];
            members.push((bl, a));
            members.push((bl, b));
        }
        members.sort_unstable();
        members.dedup();
        let mut block_start = vec![0u32; nb + 1];
        for &(bl, _) in &members {
            block_start[bl as usize + 1] += 1;
        }
        for i in 0..nb {
            block_start[i + 1] += block_start[i];
        }
        let block_items: Vec<u32> = members.iter().map(|&(_, v)| v).collect();

        let mut block_dynamic = vec![false; nb];
        for l in g.links() {
            if l.from == l.to || l.always_exists() {
                continue;
            }
            let key = (l.from.min(l.to), l.from.max(l.to));
            let e = pairs.binary_search(&key).expect("link pair indexed");
            block_dynamic[edge_block[e] as usize] = true;
        }

        // Articulation points: nodes in more than one block.
        let mut nblocks_of = vec![0u32; n];
        let mut some_block = vec![NONE; n];
        for &(bl, v) in &members {
            nblocks_of[v as usize] += 1;
            some_block[v as usize] = bl;
        }
        let mut tree_of = vec![NONE; n];
        let mut cut_vertex = Vec::new();
        for v in 0..n {
            match nblocks_of[v] {
                0 => {}
                1 => tree_of[v] = some_block[v],
                _ => {
                    tree_of[v] = (nb + cut_vertex.len()) as u32;
                    cut_vertex.push(v as u32);
                }
            }
        }
        let nt = nb + cut_vertex.len();
        // Tree adjacency: block -- cut node for every cut vertex of the block.
        let mut tadj_start = vec![0u32; nt + 1];
        let mut tpairs: Vec<(u32, u32)> = Vec::new();
        for &(bl, v) in &members {
            let t = tree_of[v as usize];
            if t as usize >= nb {
                tpairs.push((bl, t));
                tpairs.push((t, bl));
            }
        }
        tpairs.sort_unstable();
        for &(a, _) in &tpairs {
            tadj_start[a as usize + 1] += 1;
        }
        for i in 0..nt {
            tadj_start[i + 1] += tadj_start[i];
        }
        let tadj: Vec<u32> = tpairs.iter().map(|&(_, b)| b).collect();
        let mut parent = vec![NONE; nt];
        let mut depth = vec![NONE; nt];
        let mut queue = Vec::new();
        for r in 0..nt {
            if depth[r] != NONE {
                continue;
            }
            depth[r] = 0;
            queue.clear();
            queue.push(r as u32);
            let mut head = 0;
            while head < queue.len() {
                let t = queue[head];
                head += 1;
                for &u in
                    &tadj[tadj_start[t as usize] as usize..tadj_start[t as usize + 1] as usize]
                {
                    if depth[u as usize] == NONE {
                        depth[u as usize] = depth[t as usize] + 1;
                        parent[u as usize] = t;
                        queue.push(u);
                    }
                }
            }
        }
        BlockCut {
            block_start,
            block_items,
            block_dynamic,
            tree_of,
            parent,
            depth,
            cut_vertex,
        }
    }

    /// Number of blocks.
    pub fn num_blocks(&self) -> usize {
        self.block_dynamic.len()
    }

    /// The nodes of block `b`, ascending.
    pub fn block_nodes(&self, b: u32) -> &[u32] {
        let b = b as usize;
        &self.block_items[self.block_start[b] as usize..self.block_start[b + 1] as usize]
    }

    /// True if some link with both ends in block `b` does not exist in every state.
    pub fn block_is_dynamic(&self, b: u32) -> bool {
        self.block_dynamic[b as usize]
    }

    /// True if `v` is an articulation point (lies in more than one block).
    pub fn is_articulation(&self, v: u32) -> bool {
        self.tree_of[v as usize] != NONE && self.tree_of[v as usize] as usize >= self.num_blocks()
    }

    /// Fills `out` with the chain from `s` to `d`. Returns false (and leaves `out` empty) when
    /// no path joins them in any state, or when `s == d`.
    pub fn chain(&self, s: u32, d: u32, out: &mut Chain) -> bool {
        out.blocks.clear();
        out.entry.clear();
        out.exit.clear();
        let (ts, td) = (self.tree_of[s as usize], self.tree_of[d as usize]);
        if s == d || ts == NONE || td == NONE {
            return false;
        }
        // Tree path by climbing from both ends to the common ancestor.
        let (mut a, mut b) = (ts, td);
        let mut up: Vec<u32> = Vec::new();
        let mut down: Vec<u32> = Vec::new();
        while self.depth[a as usize] > self.depth[b as usize] {
            up.push(a);
            a = self.parent[a as usize];
        }
        while self.depth[b as usize] > self.depth[a as usize] {
            down.push(b);
            b = self.parent[b as usize];
        }
        while a != b {
            if a == NONE || b == NONE {
                return false;
            }
            up.push(a);
            down.push(b);
            a = self.parent[a as usize];
            b = self.parent[b as usize];
            if a == NONE || b == NONE {
                // Different trees.
                return false;
            }
        }
        up.push(a);
        up.extend(down.iter().rev());
        let nb = self.num_blocks() as u32;
        for (j, &t) in up.iter().enumerate() {
            if t >= nb {
                continue;
            }
            let entry = if j == 0 {
                s
            } else {
                self.cut_vertex[(up[j - 1] - nb) as usize]
            };
            let exit = if j + 1 == up.len() {
                d
            } else {
                self.cut_vertex[(up[j + 1] - nb) as usize]
            };
            out.blocks.push(t);
            out.entry.push(entry);
            out.exit.push(exit);
        }
        true
    }

    /// Decides what the waypoint instance `s -> d` via `via` reduces to, given its chain
    /// (`connected` as returned by [`BlockCut::chain`]). See the module documentation for why
    /// each case is exact.
    pub fn classify_waypoint(
        &self,
        s: u32,
        d: u32,
        via: u32,
        chain: &Chain,
        connected: bool,
    ) -> WaypointReduction {
        if via == s || via == d {
            return WaypointReduction::Never;
        }
        if !connected {
            // `s` never reaches `d`: the run decides (the violation is FALSE).
            return WaypointReduction::Chain;
        }
        let k = chain.blocks.len();
        // Articulation points on the chain: every path passes through them, whatever links
        // exist, so in every state where `s` reaches `d` every path visits `via`.
        if chain.exit[..k - 1].contains(&via) {
            return WaypointReduction::Never;
        }
        let holder = chain
            .blocks
            .iter()
            .position(|&b| self.block_nodes(b).binary_search(&via).is_ok());
        let dynamic_except = |skip: Option<usize>| {
            chain
                .blocks
                .iter()
                .enumerate()
                .any(|(j, &b)| Some(j) != skip && self.block_is_dynamic(b))
        };
        match holder {
            None if !dynamic_except(None) => WaypointReduction::Always,
            None => WaypointReduction::Chain,
            Some(j) if !dynamic_except(Some(j)) => WaypointReduction::Within {
                block: chain.blocks[j],
                entry: chain.entry[j],
                exit: chain.exit[j],
            },
            Some(_) => WaypointReduction::Chain,
        }
    }
}

/// One run of the weighted IGP executor planned by [`plan_igp_task`]: destination, early-exit
/// targets, the nodes it is restricted to, and the instances it decides.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlannedRun {
    /// Destination of the run.
    pub dest: u32,
    /// Early-exit targets, ascending.
    pub targets: Vec<u32>,
    /// Nodes the run is restricted to, ascending.
    pub nodes: Vec<u32>,
    /// `(instance, property)` pairs decided from this run's label DAG; the property may be a
    /// reduced one (another source and destination than the instance's).
    pub items: Vec<(u32, Property)>,
}

/// The plan of one weighted IGP task.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IgpPlan {
    /// Instances decided without a run: `(instance, violated in every state)`. Those not
    /// violated in every state are never violated.
    pub decided: Vec<(u32, bool)>,
    /// The runs, in a deterministic order.
    pub runs: Vec<PlannedRun>,
}

/// Splits the instances of one weighted IGP task (all towards the router `d` of their
/// `Property::dst`, given as `props`) into runs restricted by the block-cut tree, and instances
/// decided statically (see the module documentation).
///
/// Waypoint instances that reduce to the same block and exit share one run. Every other
/// instance goes to one run towards `d` on the union of the chains of those instances.
pub fn plan_igp_task(bc: &BlockCut, d: u32, props: &[(u32, Property)], plan: &mut IgpPlan) {
    plan.decided.clear();
    plan.runs.clear();
    let mut chain = Chain::default();
    let mut within: BTreeMap<(u32, u32), PlannedRun> = BTreeMap::new();
    let mut rest = PlannedRun {
        dest: d,
        ..PlannedRun::default()
    };
    let mut in_rest = Vec::new();
    for &(i, p) in props {
        let connected = bc.chain(p.src, d, &mut chain);
        if let PropertyKind::Waypoint { via } = p.kind {
            match bc.classify_waypoint(p.src, d, via, &chain, connected) {
                WaypointReduction::Never => {
                    plan.decided.push((i, false));
                    continue;
                }
                WaypointReduction::Always => {
                    plan.decided.push((i, true));
                    continue;
                }
                WaypointReduction::Within { block, entry, exit } => {
                    let run = within.entry((block, exit)).or_insert_with(|| PlannedRun {
                        dest: exit,
                        nodes: bc.block_nodes(block).to_vec(),
                        ..PlannedRun::default()
                    });
                    run.targets.push(entry);
                    run.items.push((
                        i,
                        Property {
                            src: entry,
                            dst: cursor_model::Target::Router(exit),
                            kind: p.kind,
                        },
                    ));
                    continue;
                }
                WaypointReduction::Chain => {}
            }
        }
        rest.targets.push(p.src);
        rest.items.push((i, p));
        in_rest.push(p.src);
        in_rest.push(d);
        for &b in &chain.blocks {
            in_rest.extend_from_slice(bc.block_nodes(b));
        }
    }
    for (_, mut run) in within {
        run.targets.sort_unstable();
        run.targets.dedup();
        plan.runs.push(run);
    }
    if !rest.items.is_empty() {
        rest.targets.sort_unstable();
        rest.targets.dedup();
        in_rest.sort_unstable();
        in_rest.dedup();
        rest.nodes = in_rest;
        plan.runs.push(rest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::igp::GLink;
    use cursor_model::Presence;

    fn graph(n: usize, edges: &[(u32, u32)], dynamic: &[(u32, u32)]) -> Graph {
        let mut links = Vec::new();
        for &(a, b) in edges {
            let p: smallvec::SmallVec<[(u32, Presence); 2]> = if dynamic.contains(&(a, b)) {
                smallvec::smallvec![(1, Presence::After(0))]
            } else {
                smallvec::smallvec![(1, Presence::Always)]
            };
            links.push(GLink {
                from: a,
                to: b,
                weights: p.clone(),
            });
            links.push(GLink {
                from: b,
                to: a,
                weights: p,
            });
        }
        Graph::new(n, links)
    }

    /// Two triangles 0-1-2 and 2-3-4 joined at 2, a pendant 5 on 4, and an isolated node 6.
    #[test]
    fn blocks_and_chain() {
        let g = graph(
            7,
            &[(0, 1), (1, 2), (0, 2), (2, 3), (3, 4), (2, 4), (4, 5)],
            &[(4, 5)],
        );
        let bc = BlockCut::new(&g);
        assert_eq!(bc.num_blocks(), 3);
        let mut blocks: Vec<Vec<u32>> = (0..3).map(|b| bc.block_nodes(b).to_vec()).collect();
        blocks.sort();
        assert_eq!(blocks, vec![vec![0, 1, 2], vec![2, 3, 4], vec![4, 5]]);
        assert!(bc.is_articulation(2) && bc.is_articulation(4));
        assert!(!bc.is_articulation(0) && !bc.is_articulation(6));
        let mut c = Chain::default();
        assert!(bc.chain(0, 5, &mut c));
        assert_eq!(c.entry, vec![0, 2, 4]);
        assert_eq!(c.exit, vec![2, 4, 5]);
        assert!(bc.block_is_dynamic(c.blocks[2]) && !bc.block_is_dynamic(c.blocks[0]));
        assert!(!bc.chain(0, 6, &mut c));
        assert!(bc.chain(3, 1, &mut c));
        assert_eq!((c.entry.clone(), c.exit.clone()), (vec![3, 2], vec![2, 1]));
        // Waypoints for 3 -> 1.
        let w = |via| bc.classify_waypoint(3, 1, via, &c, true);
        assert_eq!(w(2), WaypointReduction::Never);
        assert_eq!(w(5), WaypointReduction::Always);
        assert_eq!(
            w(0),
            WaypointReduction::Within {
                block: c.blocks[1],
                entry: 2,
                exit: 1
            }
        );
        // With the dynamic pendant on the chain, a waypoint off the chain needs a run.
        assert!(bc.chain(5, 0, &mut c));
        assert_eq!(
            bc.classify_waypoint(5, 0, 6, &c, true),
            WaypointReduction::Chain
        );
        assert_eq!(
            bc.classify_waypoint(5, 0, 4, &c, true),
            WaypointReduction::Never
        );
    }

    /// A path of 200,000 nodes: the iterative search must not overflow the stack.
    #[test]
    fn long_chain() {
        let n = 200_000u32;
        let edges: Vec<(u32, u32)> = (0..n - 1).map(|i| (i, i + 1)).collect();
        let bc = BlockCut::new(&graph(n as usize, &edges, &[]));
        assert_eq!(bc.num_blocks(), (n - 1) as usize);
        let mut c = Chain::default();
        assert!(bc.chain(0, n - 1, &mut c));
        assert_eq!(c.blocks.len(), (n - 1) as usize);
    }
}
