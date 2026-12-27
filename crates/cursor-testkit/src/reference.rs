//! Paper-literal symbolic reference for the IGP: Alg. 1 (PropagateRoute), Alg. 2 (MergeRoute)
//! and Alg. 3 (the Bellman-Ford loop), over BDD guards in the executor's own [`Ctx`], so that
//! equal functions are equal handles and results compare with `==`.
//!
//! A route is a list of entries `(c : s)`: cost `c` in the states of `s`. [`INF`] stands for
//! infinity.

use std::collections::BTreeMap;

use cursor_bdd::Bdd;
use cursor_core::igp::{GLink, Graph, LabelDag};
use cursor_core::sym::Ctx;

/// Infinite cost.
pub const INF: u64 = u64::MAX;

/// A route: entries `(cost, states)`.
pub type Route = Vec<(u64, Bdd)>;

/// Alg. 1, PropagateRoute: the route `r` of a link's head, seen from its tail. For each entry
/// `(c : s)` and each weight entry `(w, presence)` of the link, `g = s AND presence`; if `g` is
/// not empty, add `(c + w : g)`. This covers the three cases of the paper (`s` implies `v_i`,
/// `s` implies `NOT v_i`, or `s` is split in two); a link absent in a state contributes nothing
/// there. Infinite entries propagate nothing.
pub fn propagate_route(ctx: &mut Ctx, r: &[(u64, Bdd)], link: &GLink) -> Route {
    let mut out = Vec::new();
    for &(c, s) in r {
        if c == INF {
            continue;
        }
        for &(w, p) in &link.weights {
            let pg = ctx.presence(p);
            let g = ctx.mgr.and(s, pg);
            if !g.is_false() {
                out.push((c + u64::from(w), g));
            }
        }
    }
    out
}

/// Alg. 2, MergeRoute: merges the propagated route `rp` into the target route `rt`. For each
/// propagated entry `(c_p : s_p)` and each target entry `(c_t : s_t)` with `s_p AND s_t` not
/// empty and `c_p < c_t`: if `s_p` covers `s_t`, the entry becomes `(c_p : s_t)`; otherwise it
/// is replaced by `(c_p : s_t AND s_p)` and `(c_t : s_t AND NOT s_p)`. Returns whether anything
/// changed.
pub fn merge_route(ctx: &mut Ctx, rt: &mut Route, rp: &[(u64, Bdd)]) -> bool {
    let mut changed = false;
    for &(cp, sp) in rp {
        let mut next = Vec::with_capacity(rt.len() + 1);
        for &(ct, st) in rt.iter() {
            let both = ctx.mgr.and(sp, st);
            if cp < ct && !both.is_false() {
                changed = true;
                let rest = ctx.mgr.and_not(st, sp);
                if rest.is_false() {
                    next.push((cp, st));
                } else {
                    next.push((cp, both));
                    next.push((ct, rest));
                }
            } else {
                next.push((ct, st));
            }
        }
        *rt = next;
    }
    changed
}

/// ORs the guards of entries with equal cost (the route denotes the same function; this only
/// keeps the entry lists short).
fn compact(ctx: &mut Ctx, r: &mut Route) {
    let mut m: BTreeMap<u64, Bdd> = BTreeMap::new();
    for &(c, s) in r.iter() {
        let e = m.entry(c).or_insert(Bdd::FALSE);
        *e = ctx.mgr.or(*e, s);
    }
    *r = m.into_iter().collect();
}

/// Alg. 3: every node starts with `(INF : TRUE)`, the destination with `(0 : TRUE)`. Repeat
/// until nothing changes: for each node `i` and each link `j -> i`, propagate `i`'s route (its
/// distance to the destination) over the link and merge it into `j`'s route.
pub fn bellman_ford(ctx: &mut Ctx, g: &Graph, dest: u32) -> Vec<Route> {
    let n = g.num_nodes();
    let mut routes: Vec<Route> = vec![vec![(INF, Bdd::TRUE)]; n];
    routes[dest as usize] = vec![(0, Bdd::TRUE)];
    loop {
        let mut changed = false;
        for i in 0..n as u32 {
            for &l in g.incoming(i) {
                let link = g.link(l);
                let j = link.from as usize;
                let rp = propagate_route(ctx, &routes[i as usize], link);
                if merge_route(ctx, &mut routes[j], &rp) {
                    changed = true;
                    compact(ctx, &mut routes[j]);
                }
            }
        }
        if !changed {
            return routes;
        }
    }
}

/// A route as the map cost -> guard: entries of equal cost OR-ed, infinity dropped.
pub fn route_costs(ctx: &mut Ctx, r: &[(u64, Bdd)]) -> BTreeMap<u64, Bdd> {
    let mut m: BTreeMap<u64, Bdd> = BTreeMap::new();
    for &(c, s) in r {
        if c == INF {
            continue;
        }
        let e = m.entry(c).or_insert(Bdd::FALSE);
        *e = ctx.mgr.or(*e, s);
    }
    m
}

/// The labels of `node` as the map cost -> guard.
pub fn dag_costs(ctx: &mut Ctx, dag: &LabelDag, node: u32) -> BTreeMap<u64, Bdd> {
    let mut m: BTreeMap<u64, Bdd> = BTreeMap::new();
    for l in dag.labels_of(node) {
        let e = m.entry(l.cost).or_insert(Bdd::FALSE);
        *e = ctx.mgr.or(*e, l.guard);
    }
    m
}
