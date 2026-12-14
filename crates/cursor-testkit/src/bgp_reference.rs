//! Paper-literal symbolic reference for BGP: the pull form of Eq. 6 over the BiNode RMG, in the
//! executor's own [`Ctx`], so that equal functions are equal handles.
//!
//! Weighted label DAGs towards every egress router of the class are computed up front. The RMG
//! nodes are visited in topological order; at each node one flat [`sweep`] runs over the
//! candidates of all in-edges (plus the external routes at `dbest(e)`), every candidate
//! expanded by the labels of the node's router towards the candidate's egress, with the full
//! nine-step key. No tiers, nothing on demand, no collapsed mode.

use cursor_bdd::Bdd;
use cursor_core::bgp::{is_best, router_of, Class, Rmg};
use cursor_core::igp::{run, Graph, IgpOptions, IgpScratch, LabelDag};
use cursor_core::sym::{sweep, Cand, Ctx, Sym};
use cursor_model::RouterId;

/// The nine-step key of design.md, section 9: class, `u32::MAX - local_pref`, AS-path length,
/// origin, MED, egress is not the router itself, IGP cost, egress id, route index.
pub type Key = (u8, u32, u32, u8, u32, bool, u64, RouterId, u32);

/// Per RMG node, the selected routes of `class` as `(route index, guard)`, ascending route.
/// Collapsed mode is ignored: routes are always told apart.
pub fn binode(ctx: &mut Ctx, rmg: &Rmg, graph: &Graph, class: &Class) -> Vec<Vec<(u32, Bdd)>> {
    let opts = IgpOptions::default();
    let mut scratch = IgpScratch::new();
    let mut dags: Vec<(RouterId, LabelDag)> = Vec::new();
    for &e in &class.egresses {
        let mut dag = LabelDag::new();
        run(ctx, graph, e, &[], &opts, &mut scratch, &mut dag).expect("no node budget");
        dags.push((e, dag));
    }
    let dag_of = |e: RouterId| -> &LabelDag {
        &dags
            .iter()
            .find(|(x, _)| *x == e)
            .expect("DAG of an egress")
            .1
    };
    let nn = rmg.num_nodes();
    let mut ins: Vec<Vec<(u32, u32)>> = vec![Vec::new(); nn];
    for v in 0..nn as u32 {
        for (k, e) in rmg.out_edges(v).iter().enumerate() {
            ins[e.to as usize].push((v, k as u32));
        }
    }
    let mut routes: Vec<Vec<(u32, Bdd)>> = vec![Vec::new(); nn];
    let mut out: Sym<u32> = Sym::new();
    for &v in rmg.order() {
        let i = router_of(v);
        // Unexpanded candidates: (route, class, guard).
        let mut raw: Vec<(u32, u8, Bdd)> = Vec::new();
        if !is_best(v) {
            for (r, route) in class.routes.iter().enumerate() {
                if route.egress == i {
                    let g = ctx.presence(route.presence);
                    raw.push((r as u32, 0, g));
                }
            }
        }
        for &(u, k) in &ins[v as usize] {
            let e = rmg.out_edges(u)[k as usize];
            let pg = ctx.presence(e.presence);
            for &(r, g) in &routes[u as usize] {
                let g = ctx.mgr.and(g, pg);
                if !g.is_false() {
                    raw.push((r, e.class, g));
                }
            }
        }
        let mut cands: Vec<Cand<Key, u32>> = Vec::new();
        for (r, cl, g) in raw {
            let route = &class.routes[r as usize];
            for l in dag_of(route.egress).labels_of(i) {
                let gl = ctx.mgr.and(g, l.guard);
                if gl.is_false() {
                    continue;
                }
                let a = route.attrs;
                cands.push(Cand {
                    key: (
                        cl,
                        u32::MAX - a.local_pref,
                        a.as_path_len,
                        a.origin,
                        a.med,
                        route.egress != i,
                        l.cost,
                        route.egress,
                        r,
                    ),
                    val: r,
                    guard: gl,
                });
            }
        }
        sweep(&mut ctx.mgr, &mut cands, &mut out);
        let mut sel: Vec<(u32, Bdd)> = out.entries().to_vec();
        sel.sort_unstable_by_key(|x| x.0);
        routes[v as usize] = sel;
    }
    routes
}
