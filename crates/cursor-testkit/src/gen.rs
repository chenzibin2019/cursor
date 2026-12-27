//! Random small instances for the cross-checks: IGP-only networks ([`random_network`]), BGP
//! networks ([`random_bgp_network`]) and networks with eBGP sessions between their routers
//! ([`random_ebgp_network`]).
//!
//! Networks are connected, with small weights (1 to 10 by default) so that equal-cost paths are
//! common. Updates are drawn from `set_weight` (both directions or one), `add_link` and
//! `remove_link`, and every directed link is touched by at most one update, as the model
//! requires. Updates sometimes bundle two deltas.

use std::collections::{BTreeMap, BTreeSet};

use cursor_model::spec::{
    AsnSpec, Delta, Dst, ExternalSpec, LinkSpec, PropertySpec, RouterPair, SessionSpec, UpdateSpec,
    WILDCARD,
};
use cursor_model::{Network, SessionKind, Spec};

use crate::rng::Rng;

/// Shape of the random instances.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct GenConfig {
    /// Fewest routers.
    pub min_routers: usize,
    /// Most routers.
    pub max_routers: usize,
    /// Largest initial or new weight.
    pub max_weight: u32,
    /// Most updates.
    pub max_updates: usize,
    /// Most property specs (each one instance, no wildcards).
    pub max_properties: usize,
    /// Allow `add_link` and `remove_link`.
    pub existence_changes: bool,
    /// Allow directed `set_weight` and asymmetric initial weights.
    pub directed: bool,
}

impl Default for GenConfig {
    fn default() -> Self {
        GenConfig {
            min_routers: 3,
            max_routers: 8,
            max_weight: 10,
            max_updates: 10,
            max_properties: 6,
            existence_changes: true,
            directed: true,
        }
    }
}

fn name(i: usize) -> String {
    format!("R{i}")
}

/// A random spec.
pub fn random_spec(rng: &mut Rng, cfg: &GenConfig) -> Spec {
    let n = rng.range(cfg.min_routers as u64, cfg.max_routers as u64) as usize;
    let mut spec = Spec::new((0..n).map(name));
    let w = |rng: &mut Rng| rng.range(1, u64::from(cfg.max_weight)) as u32;

    // A random spanning tree plus a few chords.
    let mut linked: BTreeSet<(usize, usize)> = BTreeSet::new();
    for i in 1..n {
        let j = rng.index(i);
        linked.insert((j, i));
    }
    let extra = rng.index(n + 1);
    for _ in 0..extra {
        let a = rng.index(n);
        let b = rng.index(n);
        if a != b {
            linked.insert((a.min(b), a.max(b)));
        }
    }
    let initial: Vec<(usize, usize)> = linked.iter().copied().collect();
    for &(a, b) in &initial {
        if cfg.directed && rng.chance(1, 5) {
            spec.links
                .push(LinkSpec::asymmetric(name(a), name(b), w(rng), w(rng)));
        } else {
            spec.links.push(LinkSpec::new(name(a), name(b), w(rng)));
        }
    }

    // Directed links touched so far, and pairs added by updates.
    let mut touched: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut added: BTreeSet<(usize, usize)> = BTreeSet::new();
    let num_updates = rng.index(cfg.max_updates + 1);
    for u in 0..num_updates {
        let ndeltas = if rng.chance(1, 5) { 2 } else { 1 };
        let mut deltas = Vec::new();
        for _ in 0..ndeltas {
            for _attempt in 0..20 {
                let kind = rng.index(4);
                let free = |p: &(usize, usize), touched: &BTreeSet<(usize, usize)>| {
                    !touched.contains(p) && !touched.contains(&(p.1, p.0))
                };
                match kind {
                    0 | 1 if kind == 0 || cfg.directed => {
                        let (a, b) = initial[rng.index(initial.len())];
                        let (a, b) = if rng.chance(1, 2) { (a, b) } else { (b, a) };
                        if kind == 0 {
                            if !free(&(a, b), &touched) {
                                continue;
                            }
                            touched.insert((a, b));
                            touched.insert((b, a));
                            deltas.push(Delta::set_weight(name(a), name(b), w(rng)));
                        } else {
                            if touched.contains(&(a, b)) {
                                continue;
                            }
                            touched.insert((a, b));
                            deltas.push(Delta::set_weight_directed(name(a), name(b), w(rng)));
                        }
                        break;
                    }
                    2 if cfg.existence_changes => {
                        let a = rng.index(n);
                        let b = rng.index(n);
                        let p = (a.min(b), a.max(b));
                        if a == b || linked.contains(&p) || added.contains(&p) {
                            continue;
                        }
                        added.insert(p);
                        touched.insert((a, b));
                        touched.insert((b, a));
                        deltas.push(Delta::add_link(name(a), name(b), w(rng)));
                        break;
                    }
                    3 if cfg.existence_changes => {
                        let (a, b) = initial[rng.index(initial.len())];
                        if !free(&(a, b), &touched) {
                            continue;
                        }
                        touched.insert((a, b));
                        touched.insert((b, a));
                        deltas.push(Delta::remove_link(name(a), name(b)));
                        break;
                    }
                    _ => {}
                }
            }
        }
        if !deltas.is_empty() {
            spec.updates.push(UpdateSpec::new(format!("u{u}"), deltas));
        }
    }

    let nprops = rng.range(1, cfg.max_properties.max(1) as u64) as usize;
    for _ in 0..nprops {
        let s = rng.index(n);
        let mut d = rng.index(n - 1);
        if d >= s {
            d += 1;
        }
        let p = match rng.index(3) {
            0 => PropertySpec::reachability(name(s), Dst::router(name(d))),
            1 => {
                // Mostly a router other than the endpoints; sometimes an endpoint (trivial).
                let via = if rng.chance(1, 8) {
                    if rng.chance(1, 2) {
                        s
                    } else {
                        d
                    }
                } else {
                    rng.index(n)
                };
                PropertySpec::waypoint(name(s), Dst::router(name(d)), name(via))
            }
            _ => PropertySpec::multipath(name(s), Dst::router(name(d)), rng.range(1, 3) as u32),
        };
        spec.properties.push(p);
    }
    spec
}

/// A random lowered network.
pub fn random_network(rng: &mut Rng, cfg: &GenConfig) -> Network {
    let spec = random_spec(rng, cfg);
    Network::from_spec(&spec)
        .unwrap_or_else(|e| panic!("generated spec does not lower: {e}\n{}", spec.to_json()))
}

/// Shape of the random BGP instances.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BgpGenConfig {
    /// Fewest routers.
    pub min_routers: usize,
    /// Most routers.
    pub max_routers: usize,
    /// Largest initial or new link weight.
    pub max_weight: u32,
    /// Most updates.
    pub max_updates: usize,
    /// Most property specs (each one instance).
    pub max_properties: usize,
    /// Allow `add_link` and `remove_link`.
    pub existence_changes: bool,
    /// Only reachability properties towards prefixes (collapsed mode becomes possible).
    pub only_reachability: bool,
    /// Also some properties towards routers.
    pub internal_properties: bool,
    /// Add a preferred-egress structure (see [`random_bgp_spec`]): waypoint instances whose
    /// relaxed violation other instances often, but not always, cover.
    pub primary: bool,
}

impl Default for BgpGenConfig {
    fn default() -> Self {
        BgpGenConfig {
            min_routers: 3,
            max_routers: 7,
            max_weight: 4,
            max_updates: 10,
            max_properties: 8,
            existence_changes: true,
            only_reachability: false,
            internal_properties: true,
            primary: false,
        }
    }
}

/// Small attribute ranges, so that ties occur at every step of the ranking. Half of the time
/// all attributes but one are the defaults, so that routes from several egress routers often
/// tie up to the IGP cost (hot potato).
fn random_external(rng: &mut Rng, router: usize, prefix: &str) -> ExternalSpec {
    let e = ExternalSpec::new(name(router), prefix);
    if rng.chance(1, 2) {
        return match rng.index(6) {
            0 => e.local_pref(200),
            1 => e.med(1),
            2 => e.as_path_len(1),
            _ => e,
        };
    }
    e.local_pref(if rng.chance(1, 4) { 200 } else { 100 })
        .as_path_len(rng.index(2) as u32)
        .origin(rng.index(2) as u8)
        .med(rng.index(2) as u32)
}

/// A random BGP spec (3 to 7 routers by default).
///
/// - IGP: a random spanning tree plus chords, weights in `1..=max_weight`.
/// - Sessions: a random order of the routers; a client session always has the earlier router
///   as reflector, in the initial configuration and in every update, so that the client
///   relation of both configurations together is acyclic and the RMG is a DAG.
/// - External routes for 1 to 3 prefixes (`p0`, `p1`, `p2`), 1 to 3 egress routers each,
///   attributes from small ranges; sometimes a prefix `twin` with exactly the routes of `p0`,
///   so that classes with several prefixes occur.
/// - Up to `max_updates` updates over every delta kind, every element touched at most once.
/// - Properties of all three kinds towards prefixes (only reachability with
///   `only_reachability`), and some towards routers.
/// - With `primary`: two distinct routers `a` and `b` announce the prefix `pp`, `a` with local
///   preference 200 and `b` with 100, and `a` alone announces `pa`; added are waypoint
///   properties "to `pp` via `a`" from one to three sources (mostly initial peers of `b`), each
///   with reachability of `pa` from the same source. `b` is mostly a router without client sessions.
///   A source that selects `b`'s route for `pp` then usually lacks `a`'s route, which is a
///   violation of the reachability of `pa`; where the class step of the ranking lets a
///   reflector prefer `b`'s client-learned route, it is not. Updates do not touch these
///   routes.
pub fn random_bgp_spec(rng: &mut Rng, cfg: &BgpGenConfig) -> Spec {
    let n = rng.range(cfg.min_routers as u64, cfg.max_routers as u64) as usize;
    let mut spec = Spec::new((0..n).map(name));
    let w = |rng: &mut Rng| rng.range(1, u64::from(cfg.max_weight)) as u32;

    let mut linked: BTreeSet<(usize, usize)> = BTreeSet::new();
    for i in 1..n {
        let j = rng.index(i);
        linked.insert((j, i));
    }
    for _ in 0..rng.index(n) {
        let a = rng.index(n);
        let b = rng.index(n);
        if a != b {
            linked.insert((a.min(b), a.max(b)));
        }
    }
    let initial: Vec<(usize, usize)> = linked.iter().copied().collect();
    for &(a, b) in &initial {
        spec.links.push(LinkSpec::new(name(a), name(b), w(rng)));
    }

    // rank[r]: position in the random order; reflectors come before their clients.
    let mut perm: Vec<usize> = (0..n).collect();
    rng.shuffle(&mut perm);
    let mut rank = vec![0usize; n];
    for (i, &r) in perm.iter().enumerate() {
        rank[r] = i;
    }
    let client = |a: usize, b: usize| -> SessionSpec {
        if rank[a] < rank[b] {
            SessionSpec::client(name(a), name(b))
        } else {
            SessionSpec::client(name(b), name(a))
        }
    };
    // Initial sessions per unordered pair: None, Some(false) peer, Some(true) client.
    let mut sessions: BTreeMap<(usize, usize), bool> = BTreeMap::new();
    let density = rng.range(3, 9);
    for a in 0..n {
        for b in a + 1..n {
            if rng.below(10) < density {
                let is_client = rng.chance(1, 2);
                sessions.insert((a, b), is_client);
                spec.ibgp.push(if is_client {
                    client(a, b)
                } else {
                    SessionSpec::peer(name(a), name(b))
                });
            }
        }
    }

    let nprefixes = rng.range(1, 3) as usize;
    let mut externals: BTreeMap<(usize, String), ()> = BTreeMap::new();
    let prefixes: Vec<String> = (0..nprefixes).map(|p| format!("p{p}")).collect();
    for p in &prefixes {
        let k = rng.range(1, 3.min(n as u64)) as usize;
        let mut routers: Vec<usize> = (0..n).collect();
        rng.shuffle(&mut routers);
        for &r in &routers[..k] {
            spec.external.push(random_external(rng, r, p));
            externals.insert((r, p.clone()), ());
        }
    }
    let mut all_prefixes = prefixes.clone();
    if rng.chance(1, 4) {
        let twins: Vec<ExternalSpec> = spec
            .external
            .iter()
            .filter(|e| e.prefix == "p0")
            .map(|e| {
                let mut t = e.clone();
                t.prefix = "twin".into();
                t
            })
            .collect();
        for t in twins {
            externals.insert((router_index(&t, n), "twin".into()), ());
            spec.external.push(t);
        }
        all_prefixes.push("twin".into());
    }

    let primary = (cfg.primary && n >= 2).then(|| {
        let a = rng.index(n);
        // Mostly a backup egress without client sessions in the initial configuration: its
        // route then reaches other routers only as a peer route, where `a`'s route wins, so
        // that a router selects `b` only where `a`'s routes, for `pp` and `pa` alike, do not
        // reach it, and the waypoint instances tend to be covered.
        let plain: Vec<usize> = (0..n)
            .filter(|&r| {
                r != a
                    && !sessions
                        .iter()
                        .any(|(&(x, y), &client)| client && (x == r || y == r))
            })
            .collect();
        let b = if !plain.is_empty() && rng.chance(3, 4) {
            plain[rng.index(plain.len())]
        } else {
            let b = rng.index(n - 1);
            if b >= a {
                b + 1
            } else {
                b
            }
        };
        for (r, p, lp) in [(a, "pp", 200), (b, "pp", 100), (a, "pa", 100)] {
            // Not in `externals`: updates leave these routes alone, so that `a`'s two routes
            // stay alike.
            spec.external
                .push(ExternalSpec::new(name(r), p).local_pref(lp));
        }
        (a, b)
    });

    let mut link_touched: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut added_links: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut session_touched: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut ext_touched: BTreeSet<(usize, String)> = BTreeSet::new();
    let num_updates = rng.index(cfg.max_updates + 1);
    for u in 0..num_updates {
        let ndeltas = if rng.chance(1, 6) { 2 } else { 1 };
        let mut deltas = Vec::new();
        for _ in 0..ndeltas {
            for _attempt in 0..30 {
                let a = rng.index(n);
                let mut b = rng.index(n - 1);
                if b >= a {
                    b += 1;
                }
                let pair = (a.min(b), a.max(b));
                match rng.index(9) {
                    // add_session
                    0 => {
                        if sessions.contains_key(&pair) || session_touched.contains(&pair) {
                            continue;
                        }
                        session_touched.insert(pair);
                        deltas.push(if rng.chance(1, 2) {
                            let c = client(a, b);
                            Delta::add_session(c.a, c.b, SessionKind::Client)
                        } else {
                            Delta::add_session(name(a), name(b), SessionKind::Peer)
                        });
                    }
                    // remove_session
                    1 => {
                        if !sessions.contains_key(&pair) || session_touched.contains(&pair) {
                            continue;
                        }
                        session_touched.insert(pair);
                        deltas.push(Delta::remove_session(name(a), name(b)));
                    }
                    // set_session: change the kind
                    2 => {
                        let Some(&is_client) = sessions.get(&pair) else {
                            continue;
                        };
                        if session_touched.contains(&pair) {
                            continue;
                        }
                        session_touched.insert(pair);
                        deltas.push(if is_client {
                            Delta::set_session(name(a), name(b), SessionKind::Peer)
                        } else {
                            let c = client(a, b);
                            Delta::set_session(c.a, c.b, SessionKind::Client)
                        });
                    }
                    // add_external (sometimes a new prefix)
                    3 => {
                        let p = if rng.chance(1, 5) {
                            "q".to_string()
                        } else {
                            prefixes[rng.index(prefixes.len())].clone()
                        };
                        let key = (a, p.clone());
                        if externals.contains_key(&key) || ext_touched.contains(&key) {
                            continue;
                        }
                        ext_touched.insert(key);
                        if p == "q" && !all_prefixes.contains(&p) {
                            all_prefixes.push(p.clone());
                        }
                        deltas.push(Delta::add_external(random_external(rng, a, &p)));
                    }
                    // remove_external / set_external
                    4 | 5 => {
                        let keys: Vec<&(usize, String)> = externals
                            .keys()
                            .filter(|k| !ext_touched.contains(*k))
                            .collect();
                        if keys.is_empty() {
                            continue;
                        }
                        let (r, p) = keys[rng.index(keys.len())].clone();
                        ext_touched.insert((r, p.clone()));
                        deltas.push(if rng.chance(1, 2) {
                            Delta::remove_external(name(r), p)
                        } else {
                            Delta::set_external(random_external(rng, r, &p))
                        });
                    }
                    // set_weight
                    6 => {
                        let (x, y) = initial[rng.index(initial.len())];
                        if link_touched.contains(&(x, y)) {
                            continue;
                        }
                        link_touched.insert((x, y));
                        deltas.push(Delta::set_weight(name(x), name(y), w(rng)));
                    }
                    // add_link
                    7 if cfg.existence_changes => {
                        if linked.contains(&pair) || added_links.contains(&pair) {
                            continue;
                        }
                        added_links.insert(pair);
                        deltas.push(Delta::add_link(name(a), name(b), w(rng)));
                    }
                    // remove_link
                    8 if cfg.existence_changes => {
                        let (x, y) = initial[rng.index(initial.len())];
                        if link_touched.contains(&(x, y)) {
                            continue;
                        }
                        link_touched.insert((x, y));
                        deltas.push(Delta::remove_link(name(x), name(y)));
                    }
                    _ => continue,
                }
                break;
            }
        }
        if !deltas.is_empty() {
            spec.updates.push(UpdateSpec::new(format!("u{u}"), deltas));
        }
    }

    let nprops = rng.range(1, cfg.max_properties.max(1) as u64) as usize;
    for _ in 0..nprops {
        let s = rng.index(n);
        if cfg.internal_properties && rng.chance(1, 5) {
            let mut d = rng.index(n - 1);
            if d >= s {
                d += 1;
            }
            let dst = Dst::router(name(d));
            spec.properties.push(match rng.index(3) {
                0 => PropertySpec::reachability(name(s), dst),
                1 => PropertySpec::waypoint(name(s), dst, name(rng.index(n))),
                _ => PropertySpec::multipath(name(s), dst, rng.range(1, 2) as u32),
            });
            continue;
        }
        let p = all_prefixes[rng.index(all_prefixes.len())].clone();
        let src = if rng.chance(1, 6) {
            WILDCARD.to_string()
        } else {
            name(s)
        };
        let dst = Dst::prefix(p);
        spec.properties.push(if cfg.only_reachability {
            PropertySpec::reachability(src, dst)
        } else {
            match rng.index(4) {
                0 | 1 => PropertySpec::reachability(src, dst),
                2 => PropertySpec::waypoint(src, dst, name(rng.index(n))),
                _ => PropertySpec::multipath(src, dst, rng.range(1, 2) as u32),
            }
        });
    }
    if let Some((a, b)) = primary {
        // Mostly initial peers of `b`: they hear `b`'s route, so they select it in the states
        // where `a`'s route does not reach them.
        let peers: Vec<usize> = (0..n)
            .filter(|&r| r != a && sessions.get(&(r.min(b), r.max(b))) == Some(&false))
            .collect();
        for _ in 0..rng.range(1, 3) {
            let src = if !peers.is_empty() && rng.chance(3, 4) {
                name(peers[rng.index(peers.len())])
            } else {
                name(rng.index(n))
            };
            spec.properties.push(PropertySpec::waypoint(
                src.clone(),
                Dst::prefix("pp"),
                name(a),
            ));
            spec.properties
                .push(PropertySpec::reachability(src, Dst::prefix("pa")));
        }
    }
    spec
}

/// The router index of an external spec built by this module.
fn router_index(e: &ExternalSpec, n: usize) -> usize {
    (0..n)
        .find(|&i| name(i) == e.router)
        .expect("router of a generated route")
}

/// A random lowered BGP network.
pub fn random_bgp_network(rng: &mut Rng, cfg: &BgpGenConfig) -> Network {
    let spec = random_bgp_spec(rng, cfg);
    Network::from_spec(&spec)
        .unwrap_or_else(|e| panic!("generated spec does not lower: {e}\n{}", spec.to_json()))
}

/// Shape of the random networks with eBGP sessions between their routers.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct EbgpGenConfig {
    /// Fewest routers.
    pub min_routers: usize,
    /// Most routers.
    pub max_routers: usize,
    /// Most AS numbers, at least 2. The fewer there are, the more paths loop detection drops.
    pub max_ases: usize,
    /// Most updates.
    pub max_updates: usize,
    /// Most property specs.
    pub max_properties: usize,
}

impl Default for EbgpGenConfig {
    fn default() -> Self {
        EbgpGenConfig {
            min_routers: 3,
            max_routers: 8,
            max_ases: 6,
            max_updates: 9,
            max_properties: 8,
        }
    }
}

/// A random spec with eBGP sessions between the routers and no links (3 to 8 routers by
/// default).
///
/// - AS numbers: 2 to `max_ases` different ones, drawn per router, so that routers share them.
/// - Sessions: each pair of routers in different ASes has one with the same probability, from
///   sparse to nearly complete networks.
/// - External routes for the prefixes `p0`, `p1`, `p2` at 1 to 3 routers each: two thirds are
///   the router's own (path length 0), the others arrive over 1 to 3 ASes.
/// - Up to `max_updates` updates: a session is added, removed or moved to another router (both in
///   one update), an external route is added, removed or changed. Every element is touched at most
///   once.
/// - Properties of all three kinds towards the prefixes, some with a wildcard source.
pub fn random_ebgp_spec(rng: &mut Rng, cfg: &EbgpGenConfig) -> Spec {
    let n = rng.range(cfg.min_routers as u64, cfg.max_routers as u64) as usize;
    let mut spec = Spec::new((0..n).map(name));
    let ases = rng.range(2, cfg.max_ases.max(2) as u64);
    let mut asn: Vec<u32> = (0..n).map(|_| 65_001 + rng.below(ases) as u32).collect();
    // Two routers in different ASes at least.
    if asn.iter().all(|&a| a == asn[0]) {
        asn[0] = 65_000;
    }
    spec.asns = (0..n).map(|r| AsnSpec::new(name(r), asn[r])).collect();
    let pair = |a: usize, b: usize| (a.min(b), a.max(b));
    let oriented = |rng: &mut Rng, (a, b): (usize, usize)| {
        if rng.chance(1, 2) {
            RouterPair::new(name(a), name(b))
        } else {
            RouterPair::new(name(b), name(a))
        }
    };

    let mut sessions: BTreeSet<(usize, usize)> = BTreeSet::new();
    let density = rng.range(3, 9);
    for a in 0..n {
        for b in a + 1..n {
            if asn[a] != asn[b] && rng.below(10) < density {
                sessions.insert((a, b));
                spec.ebgp.push(oriented(rng, (a, b)));
            }
        }
    }

    let external = |rng: &mut Rng, r: usize, p: &str| {
        let len = if rng.chance(2, 3) { 0 } else { rng.range(1, 3) };
        ExternalSpec::new(name(r), p).as_path_len(len as u32)
    };
    let prefixes: Vec<String> = (0..rng.range(1, 3)).map(|p| format!("p{p}")).collect();
    let mut externals: BTreeSet<(usize, String)> = BTreeSet::new();
    for p in &prefixes {
        let mut routers: Vec<usize> = (0..n).collect();
        rng.shuffle(&mut routers);
        for &r in &routers[..rng.range(1, 3.min(n as u64)) as usize] {
            spec.external.push(external(rng, r, p));
            externals.insert((r, p.clone()));
        }
    }

    // Elements an update has touched already, sessions added by updates included.
    let mut session_touched: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut ext_touched: BTreeSet<(usize, String)> = BTreeSet::new();
    for u in 0..rng.index(cfg.max_updates + 1) {
        let mut deltas = Vec::new();
        for _attempt in 0..30 {
            let a = rng.index(n);
            let b = rng.index(n);
            let c = rng.index(n);
            let known = |s: &(usize, usize)| sessions.contains(s);
            let can_add = |touched: &BTreeSet<(usize, usize)>, x: usize, y: usize| {
                asn[x] != asn[y] && !known(&pair(x, y)) && !touched.contains(&pair(x, y))
            };
            let can_remove = |touched: &BTreeSet<(usize, usize)>, x: usize, y: usize| {
                known(&pair(x, y)) && !touched.contains(&pair(x, y))
            };
            match rng.index(6) {
                // The session of `a` moves from `b` to `c`.
                0 | 1 => {
                    if !can_remove(&session_touched, a, b) || !can_add(&session_touched, a, c) {
                        continue;
                    }
                    session_touched.insert(pair(a, b));
                    session_touched.insert(pair(a, c));
                    deltas.push(Delta::RemoveEbgp(oriented(rng, (a, b))));
                    deltas.push(Delta::AddEbgp(oriented(rng, (a, c))));
                }
                2 => {
                    if !can_remove(&session_touched, a, b) {
                        continue;
                    }
                    session_touched.insert(pair(a, b));
                    deltas.push(Delta::RemoveEbgp(oriented(rng, (a, b))));
                }
                3 => {
                    if !can_add(&session_touched, a, b) {
                        continue;
                    }
                    session_touched.insert(pair(a, b));
                    deltas.push(Delta::AddEbgp(oriented(rng, (a, b))));
                }
                kind => {
                    let p = &prefixes[rng.index(prefixes.len())];
                    let key = (a, p.clone());
                    if ext_touched.contains(&key) {
                        continue;
                    }
                    deltas.push(match (externals.contains(&key), kind) {
                        (false, _) => Delta::add_external(external(rng, a, p)),
                        (true, 4) => Delta::remove_external(name(a), p),
                        (true, _) => Delta::set_external(external(rng, a, p)),
                    });
                    ext_touched.insert(key);
                }
            }
            break;
        }
        if !deltas.is_empty() {
            spec.updates.push(UpdateSpec::new(format!("u{u}"), deltas));
        }
    }

    for _ in 0..rng.range(1, cfg.max_properties.max(1) as u64) {
        let src = if rng.chance(1, 6) {
            WILDCARD.to_string()
        } else {
            name(rng.index(n))
        };
        let dst = Dst::prefix(prefixes[rng.index(prefixes.len())].clone());
        spec.properties.push(match rng.index(4) {
            0 => PropertySpec::reachability(src, dst),
            1 => PropertySpec::waypoint(src, dst, name(rng.index(n))),
            _ => PropertySpec::multipath(src, dst, rng.range(1, 4) as u32),
        });
    }
    spec
}

/// A random lowered network with eBGP sessions between its routers. Without any session (all
/// draws failed) it has no eBGP at all, so callers skip it.
pub fn random_ebgp_network(rng: &mut Rng, cfg: &EbgpGenConfig) -> Network {
    let spec = random_ebgp_spec(rng, cfg);
    Network::from_spec(&spec)
        .unwrap_or_else(|e| panic!("generated spec does not lower: {e}\n{}", spec.to_json()))
}
