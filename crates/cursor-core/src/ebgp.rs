//! Symbolic path-vector routing over eBGP sessions between the modelled routers (design.md,
//! section 9, "eBGP fabrics").
//!
//! With eBGP sessions ([`Network::ebgp`]) a prefix is routed hop by hop, as in a data-center
//! fabric after RFC 7938:
//!
//! - a router announces its best route on every session, with its own AS number prepended;
//! - a router drops a route whose AS path contains its own number (loop detection);
//! - it prefers the shortest AS path and forwards over all routes of that length, whatever
//!   numbers they contain ("multipath relax");
//! - of those, it announces the first: its own external route, else the one of the lowest router
//!   id. Without ECMP it also forwards over that one only.
//!
//! A session runs over the cable between its two routers, so the next hop of a route is the
//! neighbour that announced it, and no IGP is involved.
//!
//! [`run`] computes this for one class of prefixes and for every configuration state at once. Its
//! result is a [`LabelDag`], like that of [`crate::igp::run`], towards an extra node behind the
//! routers where the prefix enters the network: a label says in which states the best AS path of
//! a router has which length. An announced path is one longer than the path it extends, so the
//! routers whose best path has length `l` are known once those of all smaller lengths are, and
//! the run settles them length by length. What it carries beyond distances is the set of AS
//! numbers on a route's path, which decides who accepts the route.

use std::collections::BTreeMap;

use cursor_bdd::Bdd;
use cursor_model::{EbgpFact, Network, PrefixId, Presence, RouteAttrs, RouterId, Target, UpdateId};
// Lookup tables only, never iterated.
use rustc_hash::FxHashMap as HashMap;
use smallvec::SmallVec;

use crate::igp::{csr, IgpOptions, LEdge, Label, LabelDag, TaskTooLarge, VarOrder};
use crate::order::BoundaryOrder;
use crate::sym::Ctx;

/// "No session" marker of the edge that leaves the network at an origin.
const NONE: u32 = u32::MAX;

/// Not reached.
const INF: u64 = u64::MAX;

/// The eBGP sessions of a network, per router, and the AS numbers that several routers have.
#[derive(Clone, Debug)]
pub struct Fabric {
    sessions: Vec<EbgpFact>,
    /// Per router: its sessions, `items[start[r]..start[r + 1]]`, ascending.
    start: Vec<u32>,
    items: Vec<u32>,
    /// Per router: its AS number, if another router has the same one. Only these can make loop
    /// detection matter (see [`run`]).
    shared_as: Vec<Option<u32>>,
}

impl Fabric {
    /// The sessions and AS numbers of `net`.
    pub fn new(net: &Network) -> Fabric {
        let (start, items) = csr(
            net.num_routers(),
            net.ebgp
                .iter()
                .enumerate()
                .flat_map(|(i, s)| [(s.a, i as u32), (s.b, i as u32)]),
        );
        let mut routers: HashMap<u32, u32> = HashMap::default();
        for &asn in net.asns.iter().flatten() {
            *routers.entry(asn).or_default() += 1;
        }
        Fabric {
            sessions: net.ebgp.clone(),
            start,
            items,
            shared_as: net
                .asns
                .iter()
                .map(|asn| asn.filter(|a| routers[a] > 1))
                .collect(),
        }
    }

    /// Number of routers.
    pub fn num_routers(&self) -> usize {
        self.shared_as.len()
    }

    /// The sessions of router `r` in ascending order: position in [`Network::ebgp`], the router
    /// at the other end, and when the session exists.
    fn sessions_of(&self, r: RouterId) -> impl Iterator<Item = (u32, RouterId, Presence)> + '_ {
        let items = self.start[r as usize] as usize..self.start[r as usize + 1] as usize;
        self.items[items].iter().map(move |&s| {
            let fact = &self.sessions[s as usize];
            let other = if fact.a == r { fact.b } else { fact.a };
            (s, other, fact.presence)
        })
    }
}

/// A router where the prefixes of a class enter the network: it originates them, or learns them
/// from outside. Ordered by path length first, as [`run`] meets them.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Origin {
    /// AS numbers on the path of the external route: 0 for a prefix of the router itself.
    pub as_path_len: u32,
    /// The router.
    pub router: RouterId,
    /// When the external route exists.
    pub presence: Presence,
}

/// Prefixes that enter the network at the same routers in the same states, and are therefore
/// routed alike.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Class {
    /// The prefixes, ascending.
    pub prefixes: Vec<PrefixId>,
    /// Where they enter the network, ascending. Never empty.
    pub origins: Vec<Origin>,
    /// The property instances towards them, ascending.
    pub instances: Vec<u32>,
}

/// Groups the prefix destinations of a network with eBGP sessions into classes, in order of
/// their smallest prefix. No classes if no property instance has a prefix destination.
///
/// Fails, saying what is not supported, if such an instance exists and the network also has
/// iBGP sessions (a router would have to choose between routes learned over both), or if a route
/// to one of the prefixes has an attribute that ranks before or after the AS-path length:
/// [`run`] knows no other criterion.
pub fn slice(net: &Network) -> Result<Vec<Class>, String> {
    let mut asked = vec![false; net.num_prefixes()];
    for p in &net.properties {
        if let Target::Prefix(x) = p.dst {
            asked[x as usize] = true;
        }
    }
    if !asked.contains(&true) {
        return Ok(Vec::new());
    }
    if let Some(s) = net.sessions.first() {
        return Err(format!(
            "prefixes in a network with both eBGP and iBGP sessions (iBGP: {}-{})",
            net.router_name(s.a),
            net.router_name(s.b)
        ));
    }
    let mut origins: Vec<Vec<Origin>> = vec![Vec::new(); net.num_prefixes()];
    for e in &net.externals {
        if !asked[e.prefix as usize] {
            continue;
        }
        let plain = RouteAttrs {
            as_path_len: e.attrs.as_path_len,
            ..RouteAttrs::default()
        };
        if e.attrs != plain {
            return Err(format!(
                "a local_pref, origin or med other than the default in a network with eBGP \
                 sessions (the external route for prefix {} at {})",
                net.prefix_name(e.prefix),
                net.router_name(e.router)
            ));
        }
        origins[e.prefix as usize].push(Origin {
            as_path_len: e.attrs.as_path_len,
            router: e.router,
            presence: e.presence,
        });
    }
    let mut by_origins: BTreeMap<Vec<Origin>, usize> = BTreeMap::new();
    let mut classes: Vec<Class> = Vec::new();
    let mut class_of = vec![usize::MAX; net.num_prefixes()];
    for (p, mut origins) in origins.into_iter().enumerate() {
        if !asked[p] {
            continue;
        }
        origins.sort_unstable();
        let c = *by_origins.entry(origins.clone()).or_insert_with(|| {
            classes.push(Class {
                prefixes: Vec::new(),
                origins,
                instances: Vec::new(),
            });
            classes.len() - 1
        });
        classes[c].prefixes.push(p as PrefixId);
        class_of[p] = c;
    }
    for (i, p) in net.properties.iter().enumerate() {
        if let Target::Prefix(x) = p.dst {
            classes[class_of[x as usize]].instances.push(i as u32);
        }
    }
    Ok(classes)
}

/// The empty set of [`PathSets`].
const EMPTY: u32 = 0;

/// The AS numbers on a path, reduced to those that several routers have, as interned sets.
#[derive(Clone, Debug, Default)]
struct PathSets {
    /// Per id: the numbers, ascending.
    sets: Vec<SmallVec<[u32; 4]>>,
    ids: HashMap<SmallVec<[u32; 4]>, u32>,
}

impl PathSets {
    /// Forgets every set but the empty one, id [`EMPTY`].
    fn clear(&mut self) {
        self.sets.clear();
        self.ids.clear();
        self.sets.push(SmallVec::new());
        self.ids.insert(SmallVec::new(), EMPTY);
    }

    fn contains(&self, set: u32, asn: u32) -> bool {
        self.sets[set as usize].contains(&asn)
    }

    /// `set` with `asn`, which it does not contain.
    fn with(&mut self, set: u32, asn: u32) -> u32 {
        let mut s = self.sets[set as usize].clone();
        let at = s.partition_point(|&x| x < asn);
        s.insert(at, asn);
        if let Some(&id) = self.ids.get(&s) {
            return id;
        }
        let id = self.sets.len() as u32;
        self.sets.push(s.clone());
        self.ids.insert(s, id);
        id
    }
}

/// A route on offer to `node` in the states of `guard`: from its neighbour `from - 1`, or its own
/// external route (`from` 0). The order of `(node, from)` is the order of preference among routes
/// of the same length.
#[derive(Copy, Clone, Debug)]
struct Offer {
    node: RouterId,
    from: u32,
    /// The numbers on its path, in [`PathSets`].
    path: u32,
    /// The session it arrives on, or [`NONE`].
    session: u32,
    /// The label of the neighbour, or that of the destination.
    label: u32,
    guard: Bdd,
}

/// Work counters of the eBGP executor.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct EbgpStats {
    /// Classes routed.
    pub classes: u64,
    /// Labels created, one per router and AS-path length.
    pub labels: u64,
    /// Routes announced to a neighbour that did not drop them.
    pub announcements: u64,
}

impl EbgpStats {
    /// Adds `o` to `self`.
    pub fn add(&mut self, o: &EbgpStats) {
        self.classes += o.classes;
        self.labels += o.labels;
        self.announcements += o.announcements;
    }
}

/// Buffers of [`run`], reused between runs.
#[derive(Clone, Debug, Default)]
pub struct EbgpScratch {
    /// The offers of the current path length and of the next one.
    offers: Vec<Offer>,
    next: Vec<Offer>,
    /// What the current router announces: path sets with disjoint guards.
    best: Vec<(u32, Bdd)>,
    paths: PathSets,
    is_target: Vec<bool>,
    plan: Plan,
    /// Counters; the caller resets them.
    pub stats: EbgpStats,
}

impl EbgpScratch {
    /// Empty buffers.
    pub fn new() -> EbgpScratch {
        EbgpScratch::default()
    }
}

/// The boundary order of the variables of a run with targets (design.md, section 7, "Variable
/// order"): [`crate::order`], as for [`crate::igp::run`].
#[derive(Clone, Debug, Default)]
struct Plan {
    /// Per router: the shortest AS path it can have in some state, and the longest that its best
    /// one can have in any.
    shortest: Vec<u64>,
    longest: Vec<u64>,
    /// Per router: the fewest sessions between it and a target, in some state.
    to_target: Vec<u64>,
    here: Vec<RouterId>,
    next: Vec<RouterId>,
    /// Per update: already in `updates`. All false between calls.
    seen: Vec<bool>,
    /// The corridor graph: one edge per update.
    edges: Vec<(u32, u32)>,
    updates: Vec<UpdateId>,
    order: BoundaryOrder,
}

impl Plan {
    /// Allocates the variables of the updates on the way from the origins to the targets that
    /// have none yet.
    ///
    /// A session or external route is on the way if it is part of a path to a target that is not
    /// longer than the paths which the targets have in every state. Loop detection is left out of
    /// this, so it is only an estimate of what the run will meet, but nothing else than the
    /// order of the variables depends on it.
    fn allocate(
        &mut self,
        ctx: &mut Ctx,
        fabric: &Fabric,
        origins: &[Origin],
        targets: &[RouterId],
    ) {
        let n = fabric.num_routers();
        let Plan {
            shortest,
            longest,
            to_target,
            here,
            next,
            seen,
            edges,
            updates,
            order,
        } = self;
        let external = |o: &Origin| (u64::from(o.as_path_len), o.router);
        let ever = |_: Presence| true;
        let always = |p: Presence| p == Presence::Always;
        distances(
            fabric,
            origins.iter().map(external),
            ever,
            shortest,
            here,
            next,
        );
        let fixed = origins.iter().filter(|o| always(o.presence));
        distances(fabric, fixed.map(external), always, longest, here, next);
        let sources = targets.iter().map(|&t| (0, t));
        distances(fabric, sources, ever, to_target, here, next);
        let limit = targets.iter().map(|&t| longest[t as usize]).max();
        let limit = limit.expect("a run with targets");
        // `to` can hear a route of this length and pass it on to a target.
        let on_the_way = |len: u64, to: RouterId| {
            let rest = to_target[to as usize];
            len != INF && rest != INF && len.saturating_add(rest) <= limit
        };

        // The origins whose route is always there are one vertex with the destination.
        let dest = n as u32;
        let mut vertex: SmallVec<[RouterId; 4]> = SmallVec::new();
        vertex.extend(
            origins
                .iter()
                .filter(|o| always(o.presence))
                .map(|o| o.router),
        );
        let vertex = |r: RouterId| if vertex.contains(&r) { dest } else { r };
        seen.resize(ctx.vars.num_updates(), false);
        edges.clear();
        updates.clear();
        let mut add = |p: Presence, a: u32, b: u32| {
            if let Presence::Before(u) | Presence::After(u) = p {
                if a != b && !seen[u as usize] && ctx.vars.var_of(u).is_none() {
                    seen[u as usize] = true;
                    edges.push((a, b));
                    updates.push(u);
                }
            }
        };
        for o in origins {
            if on_the_way(u64::from(o.as_path_len), o.router) {
                add(o.presence, vertex(o.router), dest);
            }
        }
        for f in &fabric.sessions {
            let from = |r: RouterId| shortest[r as usize].saturating_add(1);
            if on_the_way(from(f.a), f.b) || on_the_way(from(f.b), f.a) {
                add(f.presence, vertex(f.a), vertex(f.b));
            }
        }
        for &u in updates.iter() {
            seen[u as usize] = false;
        }
        // Updates near the destination come first and end up on top.
        for &e in order.compute(n + 1, edges, dest).iter().rev() {
            ctx.lit(updates[e as usize], true);
        }
    }
}

/// Per router, the length of the shortest path from one of the `sources` (length so far and
/// router, ascending) over the sessions whose presence is `usable`, or [`INF`].
fn distances(
    fabric: &Fabric,
    sources: impl Iterator<Item = (u64, RouterId)>,
    usable: impl Fn(Presence) -> bool,
    dist: &mut Vec<u64>,
    here: &mut Vec<RouterId>,
    next: &mut Vec<RouterId>,
) {
    dist.clear();
    dist.resize(fabric.num_routers(), INF);
    here.clear();
    let mut sources = sources.peekable();
    let mut len = 0;
    loop {
        if here.is_empty() {
            match sources.peek() {
                Some(&(l, _)) => len = l,
                None => break,
            }
        }
        while let Some((_, r)) = sources.next_if(|&(l, _)| l == len) {
            here.push(r);
        }
        next.clear();
        for &r in here.iter() {
            if dist[r as usize] != INF {
                continue;
            }
            dist[r as usize] = len;
            let on = fabric.sessions_of(r).filter(|&(_, _, p)| usable(p));
            next.extend(
                on.map(|(_, to, _)| to)
                    .filter(|&to| dist[to as usize] == INF),
            );
        }
        std::mem::swap(here, next);
        len += 1;
    }
}

/// Routes the prefixes of a class with these `origins` (ascending) in every configuration state.
///
/// The nodes of `out` are the routers and one more, the destination, with the number of routers
/// as its id; the external route of an origin is an edge to it. The cost of a label is the length
/// of the router's best AS path, the edges are the routes it forwards over, and `settled` is where
/// it has a route at all. `targets` empty means every router; otherwise the run stops as soon as
/// every target is settled in every state, and only the labels of the targets and of the routers
/// on their paths are complete.
///
/// `opts` as in [`crate::igp::run`]. With [`VarOrder::Boundary`] and targets, the variables of
/// the updates that the run is going to meet are allocated before it starts; others when it meets
/// them.
///
/// **Loop detection** only looks at AS numbers that several routers have. If the number on a
/// route's path belongs to the receiver alone, the receiver itself announced a part of that path,
/// in every state in which the route exists; it is settled there with a shorter path, and the
/// route is no candidate whether it is dropped or not. The numbers on the path of an external
/// route are taken to be foreign to the network.
pub fn run(
    ctx: &mut Ctx,
    fabric: &Fabric,
    origins: &[Origin],
    targets: &[RouterId],
    opts: &IgpOptions,
    scratch: &mut EbgpScratch,
    out: &mut LabelDag,
) -> Result<(), TaskTooLarge> {
    let n = fabric.num_routers();
    let dest = n as u32;
    out.clear(n + 1, dest);
    out.labels.push(Label {
        node: dest,
        cost: 0,
        guard: Bdd::TRUE,
        edges: 0..0,
    });
    out.by_node[n].push(0);
    out.settled[n] = Bdd::TRUE;

    let EbgpScratch {
        offers,
        next,
        best,
        paths,
        is_target,
        plan,
        stats,
    } = scratch;
    if opts.order == VarOrder::Boundary && !targets.is_empty() {
        plan.allocate(ctx, fabric, origins, targets);
    }
    offers.clear();
    next.clear();
    paths.clear();
    stats.classes += 1;

    // Targets not yet settled in every state.
    let all = targets.is_empty();
    let mut remaining = n;
    if !all {
        is_target.clear();
        is_target.resize(n, false);
        remaining = 0;
        for &t in targets {
            if !std::mem::replace(&mut is_target[t as usize], true) {
                remaining += 1;
            }
        }
    }

    let mut origins = origins.iter().peekable();
    let mut len = 0u64;
    'lengths: loop {
        if offers.is_empty() {
            // No route is on its way: go on with the next external route.
            match origins.peek() {
                Some(o) => len = u64::from(o.as_path_len),
                None => break,
            }
        }
        while let Some(o) = origins.next_if(|o| u64::from(o.as_path_len) == len) {
            offers.push(Offer {
                node: o.router,
                from: 0,
                path: EMPTY,
                session: NONE,
                label: 0,
                guard: ctx.presence(o.presence),
            });
        }
        offers.sort_unstable_by_key(|o| (o.node, o.from, o.path));

        let mut end = 0;
        while end < offers.len() {
            let begin = end;
            let node = offers[begin].node;
            while end < offers.len() && offers[end].node == node {
                end += 1;
            }
            let settled = out.settled[node as usize];
            if settled.is_true() {
                continue;
            }

            // Selection among the offers of this router: all have the same length.
            let mgr = &mut ctx.mgr;
            let one_path = offers[begin..end]
                .iter()
                .all(|o| o.path == offers[begin].path);
            best.clear();
            let first_edge = out.edges.len() as u32;
            let mut new = Bdd::FALSE;
            let mut i = begin;
            while i < end {
                let Offer {
                    from,
                    session,
                    label,
                    ..
                } = offers[i];
                // One next hop per neighbour, whose path can differ from state to state.
                let mut hop = Bdd::FALSE;
                while i < end && offers[i].from == from {
                    let o = offers[i];
                    i += 1;
                    // Not where the router has a shorter path.
                    let g = mgr.and_not(o.guard, settled);
                    if !one_path {
                        // Announced where no neighbour before this one offers a route.
                        let b = mgr.and_not(g, new);
                        if !b.is_false() {
                            match best.iter_mut().find(|(path, _)| *path == o.path) {
                                Some((_, guard)) => *guard = mgr.or(*guard, b),
                                None => best.push((o.path, b)),
                            }
                        }
                    }
                    hop = mgr.or(hop, g);
                }
                if !opts.ecmp {
                    hop = mgr.and_not(hop, new);
                }
                if hop.is_false() {
                    continue;
                }
                out.edges.push(LEdge {
                    link: session,
                    next: label,
                    guard: hop,
                });
                new = mgr.or(new, hop);
            }
            if new.is_false() {
                continue;
            }
            if one_path {
                best.push((offers[begin].path, new));
            }
            let label = out.labels.len() as u32;
            out.labels.push(Label {
                node,
                cost: len,
                guard: new,
                edges: first_edge..out.edges.len() as u32,
            });
            out.by_node[node as usize].push(label);
            let settled = mgr.or(settled, new);
            out.settled[node as usize] = settled;
            stats.labels += 1;
            if settled.is_true() && (all || is_target[node as usize]) {
                remaining -= 1;
                if remaining == 0 {
                    // The routes of the targets only lead through labels that exist already.
                    break 'lengths;
                }
            }

            // Announcements, with the router's own number on the path.
            for &(path, guard) in best.iter() {
                let path = match fabric.shared_as[node as usize] {
                    Some(asn) => paths.with(path, asn),
                    None => path,
                };
                for (s, to, presence) in fabric.sessions_of(node) {
                    if out.settled[to as usize].is_true() {
                        continue;
                    }
                    if fabric.shared_as[to as usize].is_some_and(|asn| paths.contains(path, asn)) {
                        continue;
                    }
                    let up = ctx.presence(presence);
                    let guard = ctx.mgr.and(guard, up);
                    if guard.is_false() {
                        continue;
                    }
                    next.push(Offer {
                        node: to,
                        from: node + 1,
                        path,
                        session: s,
                        label,
                        guard,
                    });
                    stats.announcements += 1;
                }
            }
            fit_budget(ctx, opts, out, &mut offers[end..], next)?;
        }
        std::mem::swap(offers, next);
        next.clear();
        len += 1;
    }
    // The operations after the last check may have reached the hard node limit.
    if ctx.mgr.overflowed() {
        return Err(TaskTooLarge {
            nodes: ctx.mgr.num_nodes(),
            limit: opts.max_nodes,
        });
    }
    Ok(())
}

/// The node budget after a label and its announcements, by the rules of [`crate::igp::run`]
/// ([`IgpOptions::max_nodes`]). A collection keeps the guards of `out` and of the offers still to
/// be read, and rewrites them in place.
fn fit_budget(
    ctx: &mut Ctx,
    opts: &IgpOptions,
    out: &mut LabelDag,
    offers: &mut [Offer],
    next: &mut [Offer],
) -> Result<(), TaskTooLarge> {
    let over = |ctx: &Ctx, limit: usize| {
        if ctx.mgr.overflowed() || ctx.mgr.num_nodes() > limit {
            Err(TaskTooLarge {
                nodes: ctx.mgr.num_nodes(),
                limit: opts.max_nodes,
            })
        } else {
            Ok(())
        }
    };
    let r = over(ctx, opts.max_nodes);
    if r.is_ok() || !opts.collect || ctx.mgr.overflowed() {
        return r;
    }
    ctx.gc(&mut |visit| {
        out.visit_guards(&mut *visit);
        for o in offers.iter_mut().chain(next.iter_mut()) {
            visit(&mut o.guard);
        }
    });
    over(ctx, opts.max_nodes - opts.max_nodes / 8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cursor_model::spec::{
        AsnSpec, Delta, Dst, ExternalSpec, PropertySpec, RouterPair, SessionSpec, UpdateSpec,
    };
    use cursor_model::Spec;

    /// A network of routers in these ASes with these sessions, and one update per entry of
    /// `updates`.
    fn spec(ases: &[(&str, u32)], sessions: &[(&str, &str)], updates: Vec<Vec<Delta>>) -> Spec {
        let mut s = Spec::new(ases.iter().map(|&(r, _)| r));
        s.asns = ases.iter().map(|&(r, asn)| AsnSpec::new(r, asn)).collect();
        s.ebgp = sessions
            .iter()
            .map(|&(a, b)| RouterPair::new(a, b))
            .collect();
        s.updates = updates
            .into_iter()
            .enumerate()
            .map(|(u, deltas)| UpdateSpec::new(format!("u{u}"), deltas))
            .collect();
        s
    }

    /// Every external route of `spec` as one class, run for all routers.
    fn routed(spec: &Spec, ecmp: bool) -> (Ctx, LabelDag, EbgpStats) {
        let net = Network::from_spec(spec).unwrap();
        let mut origins: Vec<Origin> = net
            .externals
            .iter()
            .map(|e| Origin {
                as_path_len: e.attrs.as_path_len,
                router: e.router,
                presence: e.presence,
            })
            .collect();
        origins.sort_unstable();
        let mut ctx = Ctx::new(net.num_updates());
        let mut dag = LabelDag::new();
        let mut scratch = EbgpScratch::new();
        let opts = IgpOptions {
            ecmp,
            ..IgpOptions::default()
        };
        let fabric = Fabric::new(&net);
        run(
            &mut ctx,
            &fabric,
            &origins,
            &[],
            &opts,
            &mut scratch,
            &mut dag,
        )
        .unwrap();
        (ctx, dag, scratch.stats)
    }

    /// `(length, guard)` of every label of router `r`.
    fn lengths(dag: &LabelDag, r: u32) -> Vec<(u64, Bdd)> {
        dag.labels_of(r).map(|l| (l.cost, l.guard)).collect()
    }

    /// `(next node, guard)` of every next hop of the only label of router `r`.
    fn hops(dag: &LabelDag, r: u32) -> Vec<(u32, Bdd)> {
        assert_eq!(dag.by_node[r as usize].len(), 1);
        dag.edges_of(dag.by_node[r as usize][0])
            .iter()
            .map(|e| (dag.labels[e.next as usize].node, e.guard))
            .collect()
    }

    /// Three pods below two spines; the update moves the uplink of pod A from the first spine to
    /// the second. Pod B has only the first. Its path to A over pod C, up and down twice, is
    /// there after the move, but it passes both spines.
    #[test]
    fn a_path_through_two_spines_needs_two_ases() {
        let moved = vec![vec![
            Delta::remove_ebgp("A", "S1"),
            Delta::add_ebgp("A", "S2"),
        ]];
        let sessions = [("A", "S1"), ("B", "S1"), ("C", "S1"), ("C", "S2")];
        let ases = |s2| [("A", 10), ("B", 20), ("C", 30), ("S1", 1), ("S2", s2)];

        // One AS for both spines: each drops what the other announced.
        let mut one = spec(&ases(1), &sessions, moved.clone());
        one.external = vec![ExternalSpec::new("A", "a")];
        let (mut ctx, dag, stats) = routed(&one, true);
        let u = ctx.lit(0, true);
        assert_eq!(lengths(&dag, 0), vec![(0, Bdd::TRUE)]);
        assert_eq!(lengths(&dag, 1), vec![(2, !u)]);
        assert_eq!(hops(&dag, 2), vec![(3, !u), (4, u)]);
        assert_eq!(lengths(&dag, 3), vec![(1, !u)]);
        assert_eq!(lengths(&dag, 4), vec![(1, u)]);
        // A to S1 and to S2, S1 to B and to C, S2 to C; nothing comes back up.
        assert_eq!(
            stats,
            EbgpStats {
                classes: 1,
                labels: 5,
                announcements: 5
            }
        );

        // An AS for each: B keeps a route after the move, twice as long.
        let mut two = spec(&ases(2), &sessions, moved);
        two.external = vec![ExternalSpec::new("A", "a")];
        let (mut ctx, dag, _) = routed(&two, true);
        let u = ctx.lit(0, true);
        assert_eq!(lengths(&dag, 1), vec![(2, !u), (4, u)]);
        assert_eq!(lengths(&dag, 3), vec![(1, !u), (3, u)]);
    }

    /// `R` hears the prefix from `A` and `B` over equally long paths and passes on that of `A`,
    /// the first of them. `X` is in the AS of `A` and only takes the one of `B`, so it has a
    /// route once the session between `A` and `R` is gone.
    #[test]
    fn one_of_the_equal_routes_is_announced() {
        let mut s = spec(
            &[("A", 100), ("B", 200), ("R", 300), ("X", 100)],
            &[("A", "R"), ("R", "B"), ("R", "X")],
            vec![vec![Delta::remove_ebgp("A", "R")]],
        );
        s.external = vec![ExternalSpec::new("A", "p"), ExternalSpec::new("B", "p")];
        for ecmp in [true, false] {
            let (mut ctx, dag, _) = routed(&s, ecmp);
            let u = ctx.lit(0, true);
            let b = if ecmp { Bdd::TRUE } else { u };
            assert_eq!(hops(&dag, 2), vec![(0, !u), (1, b)], "ecmp {ecmp}");
            assert_eq!(lengths(&dag, 3), vec![(2, u)], "ecmp {ecmp}");
            assert_eq!(hops(&dag, 3), vec![(2, u)], "ecmp {ecmp}");
        }
    }

    /// `O` - `M` - `E`: `O` originates the prefix until the update withdraws it, `E` also learns
    /// it from outside over two ASes.
    #[test]
    fn external_routes_bring_their_path() {
        let mut s = spec(
            &[("O", 1), ("M", 2), ("E", 3)],
            &[("O", "M"), ("M", "E")],
            vec![vec![Delta::remove_external("O", "p")]],
        );
        s.external = vec![
            ExternalSpec::new("E", "p").as_path_len(2),
            ExternalSpec::new("O", "p"),
        ];
        let (mut ctx, dag, _) = routed(&s, true);
        let u = ctx.lit(0, true);
        assert_eq!(lengths(&dag, 0), vec![(0, !u), (4, u)]);
        assert_eq!(lengths(&dag, 1), vec![(1, !u), (3, u)]);
        // Its own external route comes first, and the one over `M` is as short. Node 3 is the
        // destination.
        assert_eq!(hops(&dag, 2), vec![(3, Bdd::TRUE), (1, !u)]);
        assert_eq!(lengths(&dag, 2), vec![(2, Bdd::TRUE)]);
        let (mut ctx, dag, _) = routed(&s, false);
        assert_eq!(hops(&dag, 2), vec![(3, Bdd::TRUE)]);
        let u = ctx.lit(0, true);
        assert_eq!(lengths(&dag, 1), vec![(1, !u), (3, u)]);
    }

    /// The destination is behind `O` and, from update 4 on, behind `Q`. `T` has a path of length 3
    /// in every state, over `P` and `Q`, and a path of the same length over `A` and `B`, which is
    /// where the updates are. `A`'s other neighbour `X` is no closer to `T` than `O` is.
    #[test]
    fn updates_near_the_destination_are_on_top() {
        let mut s = spec(
            &[
                ("O", 1),
                ("A", 2),
                ("B", 3),
                ("T", 4),
                ("X", 5),
                ("P", 6),
                ("Q", 7),
            ],
            &[
                ("A", "X"),
                ("T", "B"),
                ("A", "B"),
                ("A", "O"),
                ("O", "P"),
                ("P", "Q"),
                ("Q", "T"),
            ],
            vec![
                vec![Delta::remove_ebgp("A", "X")],
                vec![Delta::remove_ebgp("B", "T")],
                vec![Delta::remove_ebgp("A", "B")],
                vec![Delta::remove_ebgp("O", "A")],
                vec![Delta::add_external(ExternalSpec::new("Q", "p"))],
            ],
        );
        s.external = vec![ExternalSpec::new("O", "p")];
        // The updates as they get their variables. The last one is on top.
        let allocated = |targets: &[RouterId], order| {
            let net = Network::from_spec(&s).unwrap();
            let origins = [
                Origin {
                    as_path_len: 0,
                    router: 0,
                    presence: Presence::Always,
                },
                Origin {
                    as_path_len: 0,
                    router: 6,
                    presence: Presence::After(4),
                },
            ];
            let mut ctx = Ctx::new(net.num_updates());
            let opts = IgpOptions {
                order,
                ..IgpOptions::default()
            };
            let mut scratch = EbgpScratch::new();
            let mut dag = LabelDag::new();
            let fabric = Fabric::new(&net);
            run(
                &mut ctx,
                &fabric,
                &origins,
                targets,
                &opts,
                &mut scratch,
                &mut dag,
            )
            .unwrap();
            ctx.vars.allocated().map(|(_, u)| u).collect::<Vec<_>>()
        };
        let t = [3];
        // Update 0 is not on the way to `T`, so it waits until the run meets it.
        assert_eq!(allocated(&t, VarOrder::Boundary), vec![1, 2, 4, 3, 0]);
        assert_eq!(allocated(&t, VarOrder::FirstUse), vec![4, 3, 0, 2, 1]);
        // Without targets nothing is planned.
        assert_eq!(allocated(&[], VarOrder::Boundary), vec![4, 3, 0, 2, 1]);
    }

    /// A ladder in which every rung and every rail can fail: many labels per router.
    fn ladder(k: u32) -> Spec {
        let name = |side: &str, i: u32| format!("{side}{i}");
        let mut s = Spec::new((0..k).flat_map(|i| [name("L", i), name("R", i)]));
        s.asns = (0..k)
            .flat_map(|i| {
                [
                    AsnSpec::new(name("L", i), 10 + i),
                    AsnSpec::new(name("R", i), 100 + i / 2),
                ]
            })
            .collect();
        for i in 0..k {
            s.ebgp.push(RouterPair::new(name("L", i), name("R", i)));
            for side in ["L", "R"] {
                // Two neighbours on the right rail share an AS: no session between them.
                if i > 0 && (side == "L" || i % 2 == 0) {
                    s.ebgp
                        .push(RouterPair::new(name(side, i - 1), name(side, i)));
                }
            }
        }
        s.updates = s
            .ebgp
            .iter()
            .enumerate()
            .map(|(u, p)| UpdateSpec::new(format!("u{u}"), vec![Delta::RemoveEbgp(p.clone())]))
            .collect();
        s.external = vec![ExternalSpec::new("L0", "p")];
        s
    }

    /// Every label and every edge of `dag`, with its guard in 64 fixed states, one bit each.
    fn readings(ctx: &Ctx, dag: &LabelDag) -> Vec<(u32, u64, u64)> {
        let read = |f: Bdd| {
            (0..64u32).fold(0u64, |bits, state| {
                // Any fixed choice of states does: a bit of a multiplicative hash.
                let on = |v: u32| (v * 64 + state).wrapping_mul(0x9E37_79B9) >> 27 & 1 == 1;
                bits << 1 | u64::from(ctx.mgr.eval(f, on))
            })
        };
        let labels = dag.labels.iter().map(|l| (l.node, l.cost, read(l.guard)));
        let edges = dag
            .edges
            .iter()
            .map(|e| (e.link, u64::from(e.next), read(e.guard)));
        labels.chain(edges).collect()
    }

    #[test]
    fn node_budget() {
        let net = Network::from_spec(&ladder(12)).unwrap();
        let fabric = Fabric::new(&net);
        let origins = [Origin {
            as_path_len: 0,
            router: 0,
            presence: Presence::Always,
        }];
        let go = |max_nodes, collect| {
            let mut ctx = Ctx::new(net.num_updates());
            let mut dag = LabelDag::new();
            let opts = IgpOptions {
                max_nodes,
                collect,
                ..IgpOptions::default()
            };
            let mut scratch = EbgpScratch::new();
            run(
                &mut ctx,
                &fabric,
                &origins,
                &[],
                &opts,
                &mut scratch,
                &mut dag,
            )?;
            Ok((readings(&ctx, &dag), ctx.mgr.num_nodes()))
        };
        let (free, used) = go(usize::MAX, false).unwrap();
        // With an eighth less than it creates, the run has to collect on the way, and then ends
        // with the same result; without collections it gives up.
        let max = used - used / 8;
        let (tight, left) = go(max, true).unwrap();
        assert_eq!(tight, free);
        assert!(left <= max, "{left} of {max} nodes");
        let e: TaskTooLarge = go(max, false).unwrap_err();
        assert!(e.limit == max && e.nodes > max, "{e:?}");
        assert!(go(10, true).is_err());
    }

    #[test]
    fn classes_and_limits() {
        let mut s = spec(
            &[("A", 1), ("B", 2), ("C", 3)],
            &[("A", "B"), ("B", "C")],
            vec![vec![Delta::remove_external("A", "p2")]],
        );
        // p0 and p3 enter at the same routers; p2 is withdrawn by the update; nobody asks for p1.
        s.external = vec![
            ExternalSpec::new("A", "p0"),
            ExternalSpec::new("C", "p0").as_path_len(1),
            ExternalSpec::new("A", "p1"),
            ExternalSpec::new("A", "p2"),
            ExternalSpec::new("C", "p3").as_path_len(1),
            ExternalSpec::new("A", "p3"),
        ];
        let net = Network::from_spec(&s).unwrap();
        assert_eq!(slice(&net), Ok(Vec::new()));
        s.properties = ["p3", "p2", "p0"]
            .map(|p| PropertySpec::reachability("B", Dst::prefix(p)))
            .to_vec();
        let net = Network::from_spec(&s).unwrap();
        let origin = |as_path_len, router, presence| Origin {
            as_path_len,
            router,
            presence,
        };
        assert_eq!(
            slice(&net).unwrap(),
            vec![
                Class {
                    prefixes: vec![0, 3],
                    origins: vec![
                        origin(0, 0, Presence::Always),
                        origin(1, 2, Presence::Always)
                    ],
                    instances: vec![0, 2],
                },
                Class {
                    prefixes: vec![2],
                    origins: vec![origin(0, 0, Presence::Before(0))],
                    instances: vec![1],
                },
            ]
        );

        // What the run does not know is refused, for the prefixes that are asked about.
        let refused = |s: &Spec| slice(&Network::from_spec(s).unwrap()).unwrap_err();
        for route in [
            ExternalSpec::new("B", "p2").local_pref(200),
            ExternalSpec::new("B", "p2").origin(1),
            ExternalSpec::new("B", "p2").med(1),
        ] {
            let mut bad = s.clone();
            bad.external.push(route.clone());
            assert!(refused(&bad).contains("p2 at B"));
            bad.external.last_mut().unwrap().prefix = "p1".into();
            assert_eq!(slice(&Network::from_spec(&bad).unwrap()), slice(&net));
        }
        let mut bad = s.clone();
        bad.routers.push("D".into());
        bad.ibgp.push(SessionSpec::peer("A", "D"));
        assert!(refused(&bad).contains("iBGP: A-D"));
    }
}
