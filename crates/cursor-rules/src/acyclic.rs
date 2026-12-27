//! The theory of the exact search (design.md, section 5): the chosen edges must form an acyclic
//! graph.
//!
//! Every Boolean variable of the hub encoding is one edge; only its positive literal means
//! anything. The theory keeps a topological order of the nodes under the edges asserted so far
//! (Pearce and Kelly's dynamic topological order). Inserting an edge that already points forward
//! costs nothing; otherwise only the nodes between the two endpoints in the current order are
//! searched and reordered. Removing an edge never invalidates the order, and the solver removes
//! edges in exactly the reverse order of insertion, so each adjacency list is a stack and
//! backtracking is a pop.
//!
//! After each insertion `x -> y` the theory also propagates: every unassigned edge `a -> b` with
//! `b` reaching `x` and `y` reaching `a` would close a cycle, so its variable is set false, with
//! the cycle as the explanation. The two searches (breadth first, for short explanations) are
//! capped at a number of visited nodes per side; a capped search still only finds real cycles,
//! it just misses some implications, which the cycle check catches later as conflicts.

use crate::sat::{Theory, UNDEF};

/// Marks a node reached by no edge (the start of a search).
const NONE: u32 = u32::MAX;

/// Dynamic topological order of a graph whose edges are added and removed in stack order.
pub(crate) struct Acyclic {
    /// Per Boolean variable: the edge it stands for.
    edge_from: Vec<u32>,
    edge_to: Vec<u32>,
    /// `ord[v]` is the position of node `v`; `node_at` is its inverse.
    ord: Vec<u32>,
    node_at: Vec<u32>,
    /// Present edges as `(other endpoint, variable)`, most recent last.
    out: Vec<Vec<(u32, u32)>>,
    inc: Vec<Vec<(u32, u32)>>,
    /// Search marks: a node is visited forward when `mark == stamp`, backward when
    /// `mark == stamp + 1`. Stamps grow by two per insertion, so marks never need clearing.
    mark: Vec<u32>,
    stamp: u32,
    /// For the forward search: the variable of the edge by which a node was reached, and the
    /// node it came from, so that a cycle can be read back.
    parent_var: Vec<u32>,
    parent_node: Vec<u32>,
    fwd: Vec<u32>,
    bwd: Vec<u32>,
    pool: Vec<u32>,
    /// Every potential edge (present or not) by source and by target, as `(other, variable)`.
    pot_out: Vec<Vec<(u32, u32)>>,
    pot_in: Vec<Vec<(u32, u32)>>,
    /// Propagation: nodes visited per side at most (0: no propagation), marks and parents of
    /// the two searches (`*_node` is the next node towards the inserted edge).
    prop_limit: usize,
    pstamp: u32,
    fmark: Vec<u32>,
    bmark: Vec<u32>,
    fpar_var: Vec<u32>,
    fpar_node: Vec<u32>,
    bpar_var: Vec<u32>,
    bpar_node: Vec<u32>,
    reach_f: Vec<u32>,
    reach_b: Vec<u32>,
}

impl Acyclic {
    /// A graph on `num_nodes` nodes whose edge for variable `i` is `edges[i]`, with the initial
    /// topological order `initial` (a permutation of the nodes, first node first). The order is
    /// only a starting point: any permutation is correct, one that already fits the edges the
    /// search will choose saves reordering.
    pub(crate) fn new(
        num_nodes: usize,
        edges: &[(u32, u32)],
        initial: &[u32],
        prop_limit: usize,
    ) -> Acyclic {
        assert_eq!(initial.len(), num_nodes);
        let mut pot_out = vec![Vec::new(); num_nodes];
        let mut pot_in = vec![Vec::new(); num_nodes];
        if prop_limit > 0 {
            for (v, &(a, b)) in edges.iter().enumerate() {
                pot_out[a as usize].push((b, v as u32));
                pot_in[b as usize].push((a, v as u32));
            }
        }
        let prop_nodes = if prop_limit > 0 { num_nodes } else { 0 };
        let mut ord = vec![NONE; num_nodes];
        for (i, &v) in initial.iter().enumerate() {
            debug_assert_eq!(ord[v as usize], NONE, "initial order repeats a node");
            ord[v as usize] = i as u32;
        }
        Acyclic {
            edge_from: edges.iter().map(|e| e.0).collect(),
            edge_to: edges.iter().map(|e| e.1).collect(),
            ord,
            node_at: initial.to_vec(),
            out: vec![Vec::new(); num_nodes],
            inc: vec![Vec::new(); num_nodes],
            mark: vec![0; num_nodes],
            stamp: 0,
            parent_var: vec![NONE; num_nodes],
            parent_node: vec![NONE; num_nodes],
            fwd: Vec::new(),
            bwd: Vec::new(),
            pool: Vec::new(),
            pot_out,
            pot_in,
            prop_limit,
            pstamp: 0,
            fmark: vec![0; prop_nodes],
            bmark: vec![0; prop_nodes],
            fpar_var: vec![NONE; prop_nodes],
            fpar_node: vec![NONE; prop_nodes],
            bpar_var: vec![NONE; prop_nodes],
            bpar_node: vec![NONE; prop_nodes],
            reach_f: Vec::new(),
            reach_b: Vec::new(),
        }
    }

    /// The nodes in the current topological order.
    pub(crate) fn order(&self) -> &[u32] {
        &self.node_at
    }

    fn next_stamp(&mut self) -> u32 {
        if self.stamp >= u32::MAX - 2 {
            self.mark.fill(0);
            self.stamp = 0;
        }
        self.stamp += 2;
        self.stamp
    }

    /// Inserts the edge of variable `var`. If it would close a cycle, the graph is left as it
    /// was and `cycle` receives the variables of the edges on one shortest such cycle (the new
    /// edge included); the result is then `false`.
    pub(crate) fn insert(&mut self, var: u32, cycle: &mut Vec<u32>) -> bool {
        let x = self.edge_from[var as usize];
        let y = self.edge_to[var as usize];
        let ub = self.ord[x as usize];
        let lb = self.ord[y as usize];
        if lb > ub {
            self.out[x as usize].push((y, var));
            self.inc[y as usize].push((x, var));
            return true;
        }
        let s = self.next_stamp();
        // Forward, breadth first from `y` among nodes not after `x`: reaching `x` closes a cycle,
        // and breadth first makes it a shortest one (a short conflict clause).
        self.fwd.clear();
        self.fwd.push(y);
        self.mark[y as usize] = s;
        self.parent_node[y as usize] = NONE;
        let mut head = 0;
        while head < self.fwd.len() {
            let v = self.fwd[head];
            head += 1;
            for i in 0..self.out[v as usize].len() {
                let (w, ev) = self.out[v as usize][i];
                if w == x {
                    cycle.clear();
                    cycle.push(var);
                    cycle.push(ev);
                    let mut cur = v;
                    while cur != y {
                        cycle.push(self.parent_var[cur as usize]);
                        cur = self.parent_node[cur as usize];
                    }
                    return false;
                }
                // `x` is the only node at position `ub`, so `< ub` is "not after x".
                if self.mark[w as usize] != s && self.ord[w as usize] < ub {
                    self.mark[w as usize] = s;
                    self.parent_var[w as usize] = ev;
                    self.parent_node[w as usize] = v;
                    self.fwd.push(w);
                }
            }
        }
        // Backward from `x` among nodes after `y`. None of them was reached forward: that
        // would be a path from `y` to `x`.
        self.bwd.clear();
        self.bwd.push(x);
        self.mark[x as usize] = s + 1;
        let mut head = 0;
        while head < self.bwd.len() {
            let v = self.bwd[head];
            head += 1;
            for i in 0..self.inc[v as usize].len() {
                let w = self.inc[v as usize][i].0;
                if self.mark[w as usize] != s + 1 && self.ord[w as usize] > lb {
                    debug_assert_ne!(self.mark[w as usize], s);
                    self.mark[w as usize] = s + 1;
                    self.bwd.push(w);
                }
            }
        }
        // Reorder: the positions of both sets, ascending, go first to the backward set and then
        // to the forward set, each keeping its internal order.
        let ord = &self.ord;
        self.fwd.sort_unstable_by_key(|&v| ord[v as usize]);
        self.bwd.sort_unstable_by_key(|&v| ord[v as usize]);
        self.pool.clear();
        self.pool
            .extend(self.bwd.iter().chain(&self.fwd).map(|&v| ord[v as usize]));
        self.pool.sort_unstable();
        for (i, &v) in self.bwd.iter().chain(&self.fwd).enumerate() {
            let p = self.pool[i];
            self.ord[v as usize] = p;
            self.node_at[p as usize] = v;
        }
        self.out[x as usize].push((y, var));
        self.inc[y as usize].push((x, var));
        true
    }

    /// After inserting the edge of `var` (`x -> y`): appends to `implied` the negative literal of
    /// every unassigned edge `a -> b` with `b ->* x` and `y ->* a`, each preceded by its
    /// explanation's length and followed by the negative literals of the cycle's other edges.
    fn propagate(&mut self, var: u32, assign: &[u8], implied: &mut Vec<u32>) {
        let x = self.edge_from[var as usize];
        let y = self.edge_to[var as usize];
        if self.pstamp == u32::MAX {
            self.fmark.fill(0);
            self.bmark.fill(0);
            self.pstamp = 0;
        }
        self.pstamp += 1;
        let s = self.pstamp;
        let limit = self.prop_limit;
        // Nodes reachable from `y`, breadth first.
        self.reach_f.clear();
        self.reach_f.push(y);
        self.fmark[y as usize] = s;
        let mut head = 0;
        'f: while head < self.reach_f.len() {
            let v = self.reach_f[head];
            head += 1;
            for i in 0..self.out[v as usize].len() {
                let (w, ev) = self.out[v as usize][i];
                if self.fmark[w as usize] != s {
                    if self.reach_f.len() >= limit {
                        break 'f;
                    }
                    self.fmark[w as usize] = s;
                    self.fpar_var[w as usize] = ev;
                    self.fpar_node[w as usize] = v;
                    self.reach_f.push(w);
                }
            }
        }
        // Nodes that reach `x`.
        self.reach_b.clear();
        self.reach_b.push(x);
        self.bmark[x as usize] = s;
        let mut head = 0;
        'b: while head < self.reach_b.len() {
            let v = self.reach_b[head];
            head += 1;
            for i in 0..self.inc[v as usize].len() {
                let (w, ev) = self.inc[v as usize][i];
                if self.bmark[w as usize] != s {
                    if self.reach_b.len() >= limit {
                        break 'b;
                    }
                    self.bmark[w as usize] = s;
                    self.bpar_var[w as usize] = ev;
                    self.bpar_node[w as usize] = v;
                    self.reach_b.push(w);
                }
            }
        }
        // Candidate edges from the smaller side.
        let from_f = self.reach_f.len() <= self.reach_b.len();
        let side = if from_f { &self.reach_f } else { &self.reach_b };
        for &v in side {
            let pot = if from_f {
                &self.pot_out[v as usize]
            } else {
                &self.pot_in[v as usize]
            };
            for &(o, e) in pot {
                let (a, b) = if from_f { (v, o) } else { (o, v) };
                if assign[e as usize] != UNDEF
                    || self.fmark[a as usize] != s
                    || self.bmark[b as usize] != s
                {
                    continue;
                }
                let at = implied.len();
                implied.push(0);
                implied.push(e << 1 | 1);
                let mut cur = b;
                while cur != x {
                    implied.push(self.bpar_var[cur as usize] << 1 | 1);
                    cur = self.bpar_node[cur as usize];
                }
                implied.push(var << 1 | 1);
                let mid = implied.len();
                let mut cur = a;
                while cur != y {
                    implied.push(self.fpar_var[cur as usize] << 1 | 1);
                    cur = self.fpar_node[cur as usize];
                }
                // Read back from `a`; reversed, the cycle reads in order.
                implied[mid..].reverse();
                implied[at] = (implied.len() - at - 1) as u32;
            }
        }
    }

    /// Removes the edge of `var`, which must be the most recently inserted edge still present.
    pub(crate) fn remove(&mut self, var: u32) {
        let x = self.edge_from[var as usize];
        let y = self.edge_to[var as usize];
        let a = self.out[x as usize].pop();
        let b = self.inc[y as usize].pop();
        debug_assert_eq!(a, Some((y, var)));
        debug_assert_eq!(b, Some((x, var)));
    }
}

impl Theory for Acyclic {
    #[inline]
    fn assert_lit(
        &mut self,
        lit: u32,
        assign: &[u8],
        conflict: &mut Vec<u32>,
        implied: &mut Vec<u32>,
    ) -> bool {
        if lit & 1 == 1 {
            return true; // "edge absent" constrains nothing
        }
        if self.insert(lit >> 1, conflict) {
            if self.prop_limit > 0 {
                self.propagate(lit >> 1, assign, implied);
            }
            return true;
        }
        // The clause "not all of these edges": the negative literals of the cycle's variables.
        for v in conflict.iter_mut() {
            *v = *v << 1 | 1;
        }
        false
    }

    #[inline]
    fn retract_lit(&mut self, lit: u32) {
        if lit & 1 == 0 {
            self.remove(lit >> 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn forward(g: &Acyclic, edges: &[(u32, u32)], present: &[u32]) -> bool {
        let mut pos = vec![0; g.order().len()];
        for (i, &v) in g.order().iter().enumerate() {
            pos[v as usize] = i;
        }
        present
            .iter()
            .all(|&e| pos[edges[e as usize].0 as usize] < pos[edges[e as usize].1 as usize])
    }

    /// Edges 0: `0 -> 1`, 1: `1 -> 2`, 2: `2 -> 0`, from the reversed initial order: the first
    /// two reorder the nodes, the third closes the three-edge cycle and is refused with that
    /// cycle, and after removing `1 -> 2` it fits.
    #[test]
    fn three_edge_cycle() {
        let edges = [(0, 1), (1, 2), (2, 0)];
        let mut g = Acyclic::new(3, &edges, &[2, 1, 0], 0);
        let mut cycle = Vec::new();
        assert!(g.insert(0, &mut cycle));
        assert!(g.insert(1, &mut cycle));
        assert!(forward(&g, &edges, &[0, 1]));
        assert!(!g.insert(2, &mut cycle));
        // The new edge `2 -> 0`, then the edge into 2, then back to the edge leaving 0.
        assert_eq!(cycle, [2, 1, 0]);
        assert!(forward(&g, &edges, &[0, 1]));
        g.remove(1);
        assert!(g.insert(2, &mut cycle));
        assert!(forward(&g, &edges, &[0, 2]));
    }

    /// After `0 -> 1` and `1 -> 2`, the theory implies that `2 -> 0` is false, with the path
    /// `0 -> 1 -> 2` as the explanation; once `1 -> 2` is retracted, nothing is implied.
    #[test]
    fn propagation_refuses_the_closing_edge() {
        let edges = [(0, 1), (1, 2), (2, 0), (0, 2)];
        let mut g = Acyclic::new(3, &edges, &[0, 1, 2], 64);
        let mut assign = vec![UNDEF; edges.len()];
        let (mut conflict, mut implied) = (Vec::new(), Vec::new());
        assign[0] = 1;
        assert!(g.assert_lit(0, &assign, &mut conflict, &mut implied));
        assert!(implied.is_empty());
        assign[1] = 1;
        assert!(g.assert_lit(1 << 1, &assign, &mut conflict, &mut implied));
        assert_eq!(implied, [3, 2 << 1 | 1, 1, 1 << 1 | 1]);
        g.retract_lit(1 << 1);
        assign[1] = UNDEF;
        implied.clear();
        assign[3] = 1;
        assert!(g.assert_lit(3 << 1, &assign, &mut conflict, &mut implied));
        // `0 -> 2` with `0 -> 1`: `2 -> 0` closes a cycle with `0 -> 2` alone.
        assert_eq!(implied, [2, 2 << 1 | 1, 3 << 1 | 1]);
    }
}
