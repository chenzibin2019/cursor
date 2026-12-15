//! The boundary order of the BDD variables of an IGP run (design.md, section 7, "Variable
//! order"), graph part only: from the edges of the corridor graph to the order in which their
//! updates are emitted. No BDD is involved; [`crate::igp`] predicts the edges and allocates the
//! variables.
//!
//! The corridor graph has one edge per predicted update, between the ends of a link that carries
//! it. A vertex sequence is built greedily from the destination: the next vertex is the one whose
//! processing leaves the smallest boundary (vertices with at least one processed and at least one
//! unprocessed edge). Processing a vertex emits its edges that are not emitted yet. A small
//! boundary keeps the label guards small: a label guard depends on the updates of the processed
//! part only through what they fix at the boundary.
//!
//! Everything here is deterministic: ties are broken by vertex id and edge index, and no hash
//! map is involved.

/// Buffers of [`BoundaryOrder::compute`], reused between calls.
#[derive(Clone, Debug, Default)]
pub struct BoundaryOrder {
    /// Adjacency of the corridor graph as CSR: per vertex, `(other end, edge index)` in
    /// ascending edge index.
    adj_start: Vec<u32>,
    adj: Vec<(u32, u32)>,
    /// Per vertex: number of processed (emitted) edges at it.
    inside: Vec<u32>,
    /// Per edge: processed.
    done: Vec<bool>,
    /// Active vertices (at least one edge) not processed yet, in no particular order.
    open: Vec<u32>,
    /// The vertex sequence of the last call.
    seq: Vec<u32>,
    /// The edges of the last call in emission order.
    emitted: Vec<u32>,
    /// Sort buffer of one vertex's edges.
    batch: Vec<(bool, u32, u32)>,
}

impl BoundaryOrder {
    /// Empty buffers.
    pub fn new() -> BoundaryOrder {
        BoundaryOrder::default()
    }

    /// The vertex sequence and the edge emission order for the graph on vertices `0..n` with
    /// these undirected `edges` (index = position), starting at `start`.
    ///
    /// Sequence: `start` first if it has an edge; then, repeatedly, the unprocessed vertex with
    /// at least one edge whose key `(delta, rest, id)` is smallest. `rest` is its number of
    /// unprocessed edges; `delta` is the change of the boundary size if it were processed now:
    /// +1 per unprocessed edge to a vertex with no processed edge and more than one edge (it
    /// enters the boundary), -1 per unprocessed edge that is the last unprocessed edge of a
    /// boundary vertex (it leaves), and -1 if the vertex itself is on the boundary. An edge to
    /// the same neighbour is counted once per edge, with the counts before the step. Every
    /// vertex with an edge appears once.
    ///
    /// Emission: when a vertex is processed, its unprocessed edges are emitted sorted by (other
    /// end already has a processed edge first, then other end id, then edge index), and become
    /// processed.
    ///
    /// Returns the edge indices in emission order; [`BoundaryOrder::sequence`] gives the vertex
    /// sequence. Self-loops are not allowed. Costs O(V + E) for the set-up and O(E) per
    /// selection step, so O(V * E) in all.
    pub fn compute(&mut self, n: usize, edges: &[(u32, u32)], start: u32) -> &[u32] {
        // CSR adjacency in ascending edge index.
        self.adj_start.clear();
        self.adj_start.resize(n + 1, 0);
        for &(a, b) in edges {
            assert!(a != b, "self-loop in the corridor graph");
            self.adj_start[a as usize + 1] += 1;
            self.adj_start[b as usize + 1] += 1;
        }
        for i in 0..n {
            self.adj_start[i + 1] += self.adj_start[i];
        }
        self.adj.clear();
        self.adj.resize(2 * edges.len(), (0, 0));
        // `inside` serves as the fill pointer, then is zeroed.
        self.inside.clear();
        self.inside.extend_from_slice(&self.adj_start[..n]);
        for (e, &(a, b)) in edges.iter().enumerate() {
            for (x, y) in [(a, b), (b, a)] {
                let f = &mut self.inside[x as usize];
                self.adj[*f as usize] = (y, e as u32);
                *f += 1;
            }
        }
        self.inside.fill(0);
        self.done.clear();
        self.done.resize(edges.len(), false);
        self.open.clear();
        let adj_start = &self.adj_start;
        self.open
            .extend((0..n as u32).filter(|&v| adj_start[v as usize + 1] > adj_start[v as usize]));
        self.seq.clear();
        self.emitted.clear();

        if (start as usize) < n && self.deg(start) > 0 {
            let i = self.open.iter().position(|&v| v == start).expect("active");
            self.open.swap_remove(i);
            self.process(start, edges);
        }
        while !self.open.is_empty() {
            let mut best = 0usize;
            let mut best_key = self.key(self.open[0]);
            for i in 1..self.open.len() {
                let k = self.key(self.open[i]);
                if k < best_key {
                    best_key = k;
                    best = i;
                }
            }
            let v = self.open.swap_remove(best);
            self.process(v, edges);
        }
        debug_assert_eq!(self.emitted.len(), edges.len());
        &self.emitted
    }

    /// The vertex sequence of the last [`BoundaryOrder::compute`].
    pub fn sequence(&self) -> &[u32] {
        &self.seq
    }

    /// The edge indices of the last [`BoundaryOrder::compute`] in emission order.
    pub fn emitted(&self) -> &[u32] {
        &self.emitted
    }

    fn deg(&self, v: u32) -> u32 {
        self.adj_start[v as usize + 1] - self.adj_start[v as usize]
    }

    fn neighbours(&self, v: u32) -> &[(u32, u32)] {
        &self.adj[self.adj_start[v as usize] as usize..self.adj_start[v as usize + 1] as usize]
    }

    /// The selection key `(delta, rest, id)` of unprocessed vertex `v`.
    fn key(&self, v: u32) -> (i64, u32, u32) {
        let inside_v = self.inside[v as usize];
        let rest = self.deg(v) - inside_v;
        let mut delta = 0i64;
        for &(w, e) in self.neighbours(v) {
            if self.done[e as usize] {
                continue;
            }
            let dw = self.deg(w);
            let iw = self.inside[w as usize];
            if iw == 0 && dw > 1 {
                // `w` enters the boundary.
                delta += 1;
            } else if iw + 1 == dw && iw > 0 {
                // The last unprocessed edge of boundary vertex `w`: it leaves.
                delta -= 1;
            }
        }
        if inside_v > 0 && rest > 0 {
            // `v` itself is on the boundary and leaves it.
            delta -= 1;
        }
        (delta, rest, v)
    }

    /// Processes `v`: emits its unprocessed edges in the documented order.
    fn process(&mut self, v: u32, edges: &[(u32, u32)]) {
        self.seq.push(v);
        let mut batch = std::mem::take(&mut self.batch);
        batch.clear();
        for &(w, e) in self.neighbours(v) {
            if !self.done[e as usize] {
                batch.push((self.inside[w as usize] == 0, w, e));
            }
        }
        batch.sort_unstable();
        for &(_, _, e) in &batch {
            self.done[e as usize] = true;
            self.emitted.push(e);
            let (a, b) = edges[e as usize];
            self.inside[a as usize] += 1;
            self.inside[b as usize] += 1;
        }
        self.batch = batch;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every edge exactly once, the start's edges first, every vertex with an edge exactly once
    /// in the sequence, and the same result on a second call with the same buffers.
    fn check(n: usize, edges: &[(u32, u32)], start: u32) -> (Vec<u32>, Vec<u32>) {
        let mut o = BoundaryOrder::new();
        let em = o.compute(n, edges, start).to_vec();
        let seq = o.sequence().to_vec();
        let mut sorted = em.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..edges.len() as u32).collect::<Vec<_>>());
        let mut active: Vec<u32> = edges.iter().flat_map(|&(a, b)| [a, b]).collect();
        active.sort_unstable();
        active.dedup();
        let mut s = seq.clone();
        s.sort_unstable();
        assert_eq!(s, active);
        let deg_start = edges
            .iter()
            .filter(|&&(a, b)| a == start || b == start)
            .count();
        if deg_start > 0 {
            assert_eq!(seq[0], start);
            for &e in &em[..deg_start] {
                let (a, b) = edges[e as usize];
                assert!(a == start || b == start);
            }
        }
        // Determinism, also with buffers left over from another graph.
        o.compute(3, &[(0, 1), (1, 2)], 2);
        assert_eq!(o.compute(n, edges, start), &em[..]);
        assert_eq!(o.sequence(), &seq[..]);
        (seq, em)
    }

    #[test]
    fn path_from_an_end() {
        // 0 - 1 - 2 - 3 - 4, start 0. After 0 and 1, vertex 3 (key (-1, 2, 3): 2 leaves the
        // boundary, 4 has one edge and does not enter it) beats 2 (key (0, 1, 2)).
        let edges = [(0, 1), (1, 2), (2, 3), (3, 4)];
        let (seq, em) = check(5, &edges, 0);
        assert_eq!(seq, vec![0, 1, 3, 2, 4]);
        // Edges of 3: to 2 (which has a processed edge) first, then to 4.
        assert_eq!(em, vec![0, 1, 2, 3]);
    }

    #[test]
    fn path_from_the_middle() {
        // 0 - 1 - 2 - 3 - 4, start 2. Then 0, 1, 3 and 4 all have key (-1, 1, id): the smallest
        // id wins.
        let edges = [(0, 1), (1, 2), (2, 3), (3, 4)];
        let (seq, em) = check(5, &edges, 2);
        assert_eq!(seq, vec![2, 0, 3, 1, 4]);
        // Edges of 2: neither other end has a processed edge; by other end id: 1, then 3.
        assert_eq!(em, vec![1, 2, 0, 3]);
    }

    #[test]
    fn star_from_a_leaf() {
        // Centre 0 with leaves 1..=4 (edge i to leaf i + 1), start at leaf 3. The centre then
        // has key (-1, 3, 0) (it leaves the boundary; leaves never enter it), each leaf (0, 1, id).
        let edges = [(0, 1), (0, 2), (0, 3), (0, 4)];
        let (seq, em) = check(5, &edges, 3);
        assert_eq!(seq, vec![3, 0, 1, 2, 4]);
        assert_eq!(em, vec![2, 0, 1, 3]);
    }

    #[test]
    fn star_from_the_centre() {
        let edges = [(0, 4), (0, 2), (0, 3), (0, 1)];
        let (seq, em) = check(5, &edges, 0);
        // The centre's edges by other end id; the leaves then have key (0, 0, id).
        assert_eq!(seq, vec![0, 1, 2, 3, 4]);
        assert_eq!(em, vec![3, 1, 2, 0]);
    }

    #[test]
    fn cycle() {
        // 0 - 1 - 2 - 3 - 4 - 5 - 0, start 0.
        let edges = [(0, 1), (1, 2), (2, 3), (3, 4), (4, 5), (5, 0)];
        let (seq, em) = check(6, &edges, 0);
        // After 0, vertices 1 and 5 are on the boundary with key (0, 1, id): 1 first; then 2
        // and 5 tie again and 2 wins. Then 4 (key (-2, 2, 4): it closes the boundary vertices 3
        // and 5) beats 3 and 5 (key (0, 1, id)).
        assert_eq!(seq, vec![0, 1, 2, 4, 3, 5]);
        // Edges of 0 sorted by other end id: edge 0 (to 1), then edge 5 (to 5).
        assert_eq!(em, vec![0, 5, 1, 2, 3, 4]);
    }

    #[test]
    fn neighbour_with_an_emitted_edge_first() {
        // Triangle 0 1 2 with tails 2 - 3 and 1 - 4.
        let edges = [(0, 1), (0, 2), (1, 2), (2, 3), (1, 4)];
        let (seq, em) = check(5, &edges, 1);
        // Start 1: other ends 0, 2 and 4, none with a processed edge: by id.
        assert_eq!(&em[..3], &[0, 2, 4]);
        assert_eq!(seq[0], 1);
        // Then 0 has key (-1, 1, 0) (it leaves the boundary) and 2 has (-2, 2, 2) (the edge to 0
        // is 0's last, and 2 leaves the boundary): 2 wins.
        assert_eq!(seq[1], 2);
        // Edges of 2: to 0 (has a processed edge) before 3 (none), regardless of id order.
        assert_eq!(&em[3..], &[1, 3]);
    }

    #[test]
    fn two_components() {
        let edges = [(0, 1), (1, 2), (5, 6), (6, 7), (7, 5)];
        let (seq, em) = check(8, &edges, 1);
        assert_eq!(seq[0], 1);
        // After 1, its leaves 0 and 2 have no unprocessed edge (key (0, 0, id)) and the
        // triangle's vertices have key (2, 2, id): the leaves come first.
        assert_eq!(seq, vec![1, 0, 2, 5, 6, 7]);
        assert_eq!(em, vec![0, 1, 2, 4, 3]);
    }

    #[test]
    fn start_without_an_edge() {
        // The start (vertex 3) has no edge: no forced start, the rule chooses.
        let edges = [(0, 1), (1, 2)];
        let (seq, em) = check(4, &edges, 3);
        // Keys: 0 and 2 (delta +1: 1 enters; rest 1), 1 (delta 0: neither leaf enters; rest 2).
        assert_eq!(seq, vec![1, 0, 2]);
        assert_eq!(em, vec![0, 1]);
        assert!(!seq.contains(&3));
        let (seq, _) = check(4, &[], 0);
        assert!(seq.is_empty());
    }

    #[test]
    fn parallel_edges() {
        // Two edges between 0 and 1 (two updates on one link pair), and 1 - 2.
        let edges = [(0, 1), (1, 2), (0, 1)];
        let (seq, em) = check(3, &edges, 0);
        assert_eq!(seq[0], 0);
        // Both edges of 0 go to 1; by edge index.
        assert_eq!(em, vec![0, 2, 1]);
    }
}
