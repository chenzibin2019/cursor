//! Properties over a label DAG (design.md, section 8).
//!
//! Paths are never enumerated: Eq. 7 (waypoint) and Eq. 8 (multi-path) become dynamic programs
//! over the labels in creation order, which is topological because every edge points to an
//! earlier label. A DP only visits the labels that the source's labels reach through edges.
//! Reachability needs no DP: it is violated in `NOT settled[src]`.

use cursor_bdd::{Bdd, Manager};

use crate::igp::LabelDag;

/// Buffers of the dynamic programs, reused between calls.
#[derive(Clone, Debug, Default)]
pub struct FwdScratch {
    /// Per label: visited by the current reachability walk.
    mark: Vec<bool>,
    /// Labels reachable from the source, ascending (topological).
    order: Vec<u32>,
    stack: Vec<u32>,
    /// DP values, `width` per label.
    val: Vec<Bdd>,
    /// Per-edge contributions and the accumulator of the multi-path convolution.
    act: Vec<Bdd>,
    acc: Vec<Bdd>,
    next: Vec<Bdd>,
}

impl FwdScratch {
    /// Empty buffers.
    pub fn new() -> FwdScratch {
        FwdScratch::default()
    }

    /// Drops every BDD handle the buffers still hold from earlier calls (they are never read
    /// again, but a garbage collection would leave them dangling), keeping the allocations.
    pub fn forget_handles(&mut self) {
        self.val.fill(Bdd::FALSE);
        self.act.fill(Bdd::FALSE);
        self.acc.fill(Bdd::FALSE);
        self.next.fill(Bdd::FALSE);
    }

    /// Fills `order` with the labels reachable from the labels of `src`, ascending. Labels of
    /// `stop` are included but not expanded.
    fn collect(&mut self, dag: &LabelDag, src: u32, stop: Option<u32>) {
        if self.mark.len() < dag.labels.len() {
            self.mark.resize(dag.labels.len(), false);
        }
        self.order.clear();
        self.stack.clear();
        for &i in &dag.by_node[src as usize] {
            if !self.mark[i as usize] {
                self.mark[i as usize] = true;
                self.stack.push(i);
            }
        }
        while let Some(i) = self.stack.pop() {
            self.order.push(i);
            if Some(dag.labels[i as usize].node) == stop {
                continue;
            }
            for e in dag.edges_of(i) {
                if !self.mark[e.next as usize] {
                    self.mark[e.next as usize] = true;
                    self.stack.push(e.next);
                }
            }
        }
        for &i in &self.order {
            self.mark[i as usize] = false;
        }
        self.order.sort_unstable();
    }
}

/// States in which `src` reaches the destination of `dag` and some forwarding path misses
/// `via` (Eq. 7).
///
/// `avoid[i]`: FALSE if label `i`'s node is `via`; its guard if the node is the destination;
/// otherwise the OR over its edges of `edge.guard AND avoid[edge.next]`. The violation is the
/// OR of `avoid` over the labels of `src`; FALSE if `src` or the destination is `via`. States in
/// which `src` cannot reach the destination are not waypoint violations.
pub fn waypoint_violation(
    mgr: &mut Manager,
    dag: &LabelDag,
    src: u32,
    via: u32,
    scratch: &mut FwdScratch,
) -> Bdd {
    if src == via || dag.dest == via {
        return Bdd::FALSE;
    }
    scratch.collect(dag, src, Some(via));
    if scratch.val.len() < dag.labels.len() {
        scratch.val.resize(dag.labels.len(), Bdd::FALSE);
    }
    for &i in &scratch.order {
        let label = &dag.labels[i as usize];
        let a = if label.node == via {
            Bdd::FALSE
        } else if label.node == dag.dest {
            label.guard
        } else {
            let mut a = Bdd::FALSE;
            for e in dag.edges_of(i) {
                let t = mgr.and(e.guard, scratch.val[e.next as usize]);
                a = mgr.or(a, t);
            }
            a
        };
        scratch.val[i as usize] = a;
    }
    let mut viol = Bdd::FALSE;
    for &i in &dag.by_node[src as usize] {
        viol = mgr.or(viol, scratch.val[i as usize]);
    }
    viol
}

/// States in which `src` has fewer than `min_paths` distinct forwarding paths to the
/// destination of `dag` (Eq. 8); states in which it cannot reach the destination violate.
///
/// `count[i][j]`, `j` in `0..=k`, is the set of states in which label `i` has exactly `j` paths,
/// saturating at `k`. The destination has one path. Another label starts from "0 paths in its
/// guard" and folds in each edge by a saturating convolution with `edge.guard AND
/// count[edge.next][..]`. `min_paths = 0` is never violated.
pub fn multipath_violation(
    mgr: &mut Manager,
    dag: &LabelDag,
    src: u32,
    min_paths: u32,
    scratch: &mut FwdScratch,
) -> Bdd {
    if min_paths == 0 {
        return Bdd::FALSE;
    }
    let k = min_paths as usize;
    let w = k + 1;
    scratch.collect(dag, src, None);
    if scratch.val.len() < dag.labels.len() * w {
        scratch.val.resize(dag.labels.len() * w, Bdd::FALSE);
    }
    let FwdScratch {
        order,
        val,
        act,
        acc,
        next,
        ..
    } = scratch;
    act.clear();
    act.resize(w, Bdd::FALSE);
    acc.clear();
    acc.resize(w, Bdd::FALSE);
    next.clear();
    next.resize(w, Bdd::FALSE);
    for &i in order.iter() {
        let label = &dag.labels[i as usize];
        acc.fill(Bdd::FALSE);
        if label.node == dag.dest {
            // The empty path.
            acc[1.min(k)] = label.guard;
        } else {
            acc[0] = label.guard;
            for e in dag.edges_of(i) {
                // act[l]: states where the edge is used and its head has l paths (l >= 1).
                let base = e.next as usize * w;
                let mut any = Bdd::FALSE;
                for l in 1..=k {
                    act[l] = mgr.and(e.guard, val[base + l]);
                    any = mgr.or(any, act[l]);
                }
                if any.is_false() {
                    continue;
                }
                // Saturating convolution: elsewhere the edge adds no path.
                for m in 0..=k {
                    next[m] = mgr.and_not(acc[m], any);
                }
                for (j, &cj) in acc.iter().enumerate() {
                    if cj.is_false() {
                        continue;
                    }
                    for (l, &al) in act.iter().enumerate().skip(1) {
                        if al.is_false() {
                            continue;
                        }
                        let m = (j + l).min(k);
                        let t = mgr.and(cj, al);
                        next[m] = mgr.or(next[m], t);
                    }
                }
                acc.copy_from_slice(next);
            }
        }
        val[i as usize * w..(i as usize + 1) * w].copy_from_slice(acc);
    }
    let mut have = Bdd::FALSE;
    for &i in &dag.by_node[src as usize] {
        have = mgr.or(have, val[i as usize * w + k]);
    }
    !have
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::igp::{run, GLink, Graph, IgpOptions, IgpScratch};
    use crate::sym::Ctx;
    use cursor_model::Presence;

    /// A diamond 0 -> {1, 2} -> 3 with unit weights; update 0 raises 0 -> 2 to 5.
    fn diamond() -> Graph {
        let l = |from, to, w: &[(u32, Presence)]| GLink {
            from,
            to,
            weights: w.iter().copied().collect(),
        };
        use Presence::*;
        Graph::new(
            4,
            vec![
                l(0, 1, &[(1, Always)]),
                l(0, 2, &[(1, Before(0)), (5, After(0))]),
                l(1, 3, &[(1, Always)]),
                l(2, 3, &[(1, Always)]),
            ],
        )
    }

    #[test]
    fn diamond_properties() {
        let g = diamond();
        let mut ctx = Ctx::new(1);
        let mut dag = LabelDag::new();
        run(
            &mut ctx,
            &g,
            3,
            &[0],
            &IgpOptions::default(),
            &mut IgpScratch::new(),
            &mut dag,
        )
        .unwrap();
        let u = ctx.lit(0, true);
        let mut s = FwdScratch::new();
        // Via 1: violated while 0 -> 2 is cheap (equal-cost path through 2).
        assert_eq!(waypoint_violation(&mut ctx.mgr, &dag, 0, 1, &mut s), !u);
        assert_eq!(
            waypoint_violation(&mut ctx.mgr, &dag, 0, 2, &mut s),
            Bdd::TRUE
        );
        assert_eq!(
            waypoint_violation(&mut ctx.mgr, &dag, 0, 3, &mut s),
            Bdd::FALSE
        );
        assert_eq!(
            multipath_violation(&mut ctx.mgr, &dag, 0, 1, &mut s),
            Bdd::FALSE
        );
        assert_eq!(multipath_violation(&mut ctx.mgr, &dag, 0, 2, &mut s), u);
        assert_eq!(
            multipath_violation(&mut ctx.mgr, &dag, 0, 3, &mut s),
            Bdd::TRUE
        );
    }
}
