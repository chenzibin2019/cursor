//! Instances of every scenario: validity, determinism, counts, direction pairs, layout, flows.

mod common;

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap};

use cursor_model::spec::{Delta, PropertySpec, Spec};
use cursor_model::Network;
use cursor_scenarios::{generate, layout, topology, Layout, Params, Scenario, Topology};

const TOPOLOGIES: [&str; 5] = ["abilene", "ring:8", "grid:4x4", "ba:30:2", "ba:120:3"];

fn topo(spec: &str) -> Topology {
    topology(spec, 7).unwrap_or_else(|e| panic!("{spec}: {e}"))
}

/// Every flag combination a scenario accepts.
fn variants(sc: Scenario) -> Vec<Params> {
    let base = Params::default();
    let mut out = vec![base.clone()];
    if !sc.is_igp() && !sc.is_two_sided() && !sc.is_rehome() {
        out.push(Params {
            shared_prefix: true,
            ..base.clone()
        });
        out.push(Params {
            primary_prefix: true,
            ..base.clone()
        });
        out.push(Params {
            shared_prefix: true,
            primary_prefix: true,
            ..base.clone()
        });
        out.push(Params {
            primary_prefix: true,
            waypoints_only: true,
            ..base.clone()
        });
    }
    if sc.has_weight_updates() {
        out.push(Params {
            directed_updates: true,
            ..base.clone()
        });
    }
    out
}

fn c2(k: usize) -> usize {
    k * k.saturating_sub(1) / 2
}

fn cross_edges(t: &Topology, part: &[u32]) -> usize {
    t.edges
        .iter()
        .filter(|&&(a, b)| part[a as usize] != part[b as usize])
        .count()
}

fn side_sizes(lay: &Layout) -> (usize, usize) {
    let a = lay.side_of.iter().filter(|&&s| s == 0).count();
    (a, lay.side_of.len() - a)
}

fn kinds(spec: &Spec) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for u in &spec.updates {
        let k = u.id.split('-').next().unwrap().to_string();
        if out.last() != Some(&k) {
            out.push(k);
        }
    }
    out
}

/// Updates, initial sessions and property entries a scenario must have, derived from its layout.
fn expected_counts(sc: Scenario, t: &Topology, lay: &Layout, p: &Params) -> (usize, usize, usize) {
    let n = t.names.len();
    let m = t.edges.len();
    let c = lay.reflectors.len();
    let dir = if p.directed_updates { 2 } else { 1 };
    let k = lay.egresses.len();
    let prefixes = k + usize::from(p.shared_prefix) + usize::from(p.primary_prefix);
    let primary = cursor_scenarios::primary_sources(lay).len();
    let bgp_props = if p.waypoints_only {
        primary
    } else {
        prefixes + primary
    };
    let rr_sessions = c2(c) + (n - c);
    let two_sided_props = || {
        (0..n)
            .map(|x| {
                lay.egresses
                    .iter()
                    .filter(|&&e| lay.side_of[e as usize] == lay.side_of[x])
                    .count()
            })
            .sum::<usize>()
    };
    match sc {
        Scenario::Fm2Scrr => (c2(n), c2(n), bgp_props),
        Scenario::Scrr2Fm => (c2(n), n - 1, bgp_props),
        Scenario::Fm2Mcrr => (c2(n) - c2(c), c2(n), bgp_props),
        Scenario::Fm2McrrRehome => (c2(n) - c2(c) + 2 * k, c2(n), bgp_props),
        Scenario::Mcrr2Fm => (c2(n) - c2(c), rr_sessions, bgp_props),
        Scenario::Fm2Msrr => {
            let cross = cross_edges(t, &lay.cluster_of);
            (c2(n) - c2(c) + dir * cross, c2(n), bgp_props)
        }
        Scenario::DoubleIgp | Scenario::HalveIgp => (dir * m, 0, usize::MAX),
        Scenario::Acquisition => {
            let (a, b) = side_sizes(lay);
            let cross = t
                .edges
                .iter()
                .filter(|&&(x, y)| lay.side_of[x as usize] != lay.side_of[y as usize])
                .count();
            (
                cross + (n - 1) + c2(a - 1) + c2(b),
                c2(a) + c2(b),
                two_sided_props(),
            )
        }
        Scenario::Split => {
            let (a, b) = side_sizes(lay);
            let cross = t
                .edges
                .iter()
                .filter(|&&(x, y)| lay.side_of[x as usize] != lay.side_of[y as usize])
                .count();
            (
                c2(a - 1) + c2(b) + (n - 1) + cross,
                n - 1,
                two_sided_props(),
            )
        }
    }
}

#[test]
fn every_scenario_lowers_and_has_the_expected_counts() {
    for ts in TOPOLOGIES {
        let t = topo(ts);
        for sc in Scenario::ALL {
            for p in variants(sc) {
                let ctx = format!("{sc} on {ts} with {p:?}");
                let spec = generate(sc, &t, &p).unwrap_or_else(|e| panic!("{ctx}: {e}"));
                let net = Network::from_spec(&spec).unwrap_or_else(|e| panic!("{ctx}: {e}"));
                assert_eq!(net.num_routers(), t.names.len(), "{ctx}");
                let lay = layout(sc, &t, &p).unwrap();
                let (updates, sessions, props) = expected_counts(sc, &t, &lay, &p);
                assert_eq!(spec.updates.len(), updates, "{ctx}: updates");
                assert_eq!(spec.ibgp.len(), sessions, "{ctx}: sessions");
                if sc.is_igp() {
                    assert!((1..=p.flows).contains(&spec.properties.len()), "{ctx}");
                    assert!(spec.external.is_empty() && spec.ibgp.is_empty(), "{ctx}");
                } else {
                    assert_eq!(spec.properties.len(), props, "{ctx}: properties");
                }
                if sc == Scenario::Fm2Scrr {
                    let n = t.names.len();
                    assert_eq!(spec.updates.len(), n * (n - 1) / 2, "{ctx}");
                }
            }
        }
    }
}

#[test]
fn update_kinds_come_in_table_order_and_sorted() {
    let t = topo("ba:30:2");
    let expect: [(Scenario, &[&str]); 10] = [
        (Scenario::Fm2Scrr, &["rr", "rm"]),
        (Scenario::Scrr2Fm, &["add", "peer"]),
        (Scenario::Fm2Mcrr, &["rr", "rm"]),
        (Scenario::Mcrr2Fm, &["add", "peer"]),
        (Scenario::Fm2Msrr, &["rr", "rm", "w"]),
        (Scenario::DoubleIgp, &["w"]),
        (Scenario::HalveIgp, &["w"]),
        (Scenario::Acquisition, &["link", "rr", "rm"]),
        (Scenario::Split, &["add", "peer", "rm", "unlink"]),
        (Scenario::Fm2McrrRehome, &["rr", "rm", "up", "down"]),
    ];
    let id = |name: &str| t.names.iter().position(|n| n == name).unwrap();
    for (sc, kinds_expected) in expect {
        let spec = generate(sc, &t, &Params::default()).unwrap();
        assert_eq!(kinds(&spec), kinds_expected, "{sc}");
        let keys: Vec<(String, usize, usize)> = spec
            .updates
            .iter()
            .map(|u| {
                let mut it = u.id.split('-');
                let k = it.next().unwrap().to_string();
                (k, id(it.next().unwrap()), id(it.next().unwrap()))
            })
            .collect();
        for w in keys.windows(2) {
            if w[0].0 == w[1].0 {
                assert!(
                    (w[0].1, w[0].2) < (w[1].1, w[1].2),
                    "{sc}: {:?} before {:?}",
                    w[0],
                    w[1]
                );
            }
        }
    }
}

#[test]
fn deterministic_and_seed_sensitive() {
    for ts in ["abilene", "ba:30:2"] {
        let t = topo(ts);
        for sc in Scenario::ALL {
            let p = Params::default();
            let a = generate(sc, &t, &p).unwrap();
            let b = generate(sc, &t, &p).unwrap();
            assert_eq!(a, b, "{sc} on {ts}");
            assert_eq!(a.to_json(), b.to_json(), "{sc} on {ts}");
            let c = generate(sc, &t, &Params { seed: 1, ..p }).unwrap();
            assert_ne!(a, c, "{sc} on {ts}: seed 1 gives the same spec as seed 0");
        }
    }
    assert_eq!(
        topology("ba:50:2", 3).unwrap(),
        topology("ba:50:2", 3).unwrap()
    );
    assert_ne!(
        topology("ba:50:2", 3).unwrap(),
        topology("ba:50:2", 4).unwrap()
    );
}

#[test]
fn direction_pairs_meet() {
    let pairs = [
        (Scenario::Fm2Scrr, Scenario::Scrr2Fm),
        (Scenario::Fm2Mcrr, Scenario::Mcrr2Fm),
        (Scenario::Acquisition, Scenario::Split),
        (Scenario::DoubleIgp, Scenario::HalveIgp),
    ];
    for ts in TOPOLOGIES {
        let t = topo(ts);
        for (fwd, back) in pairs {
            for p in variants(fwd) {
                let f = generate(fwd, &t, &p).unwrap();
                let b = generate(back, &t, &p).unwrap();
                let ctx = format!("{fwd}/{back} on {ts} with {p:?}");
                assert_eq!(common::target(&f), common::initial(&b), "{ctx}");
                assert_eq!(common::target(&b), common::initial(&f), "{ctx}");
            }
        }
    }
}

#[test]
fn rr_targets_are_the_cluster_layout() {
    let t = topo("ba:120:3");
    let p = Params::default();
    for sc in [
        Scenario::Fm2Mcrr,
        Scenario::Fm2Msrr,
        Scenario::Fm2McrrRehome,
    ] {
        let lay = layout(sc, &t, &p).unwrap();
        let target = common::target(&generate(sc, &t, &p).unwrap());
        for (a, b, kind) in &target.sessions {
            let ia = t.names.iter().position(|n| n == a).unwrap() as u32;
            let ib = t.names.iter().position(|n| n == b).unwrap() as u32;
            let refl = |x: u32| lay.reflectors.contains(&x);
            match kind {
                cursor_model::SessionKind::Peer => assert!(refl(ia) && refl(ib)),
                cursor_model::SessionKind::Client => {
                    assert!(refl(ia) && !refl(ib));
                    assert_eq!(lay.reflectors[lay.cluster_of[ib as usize] as usize], ia);
                }
            }
        }
        let c = lay.reflectors.len();
        assert_eq!(target.sessions.len(), c * (c - 1) / 2 + t.names.len() - c);
    }
    // fm2msrr doubles exactly the cross-cluster weights.
    let lay = layout(Scenario::Fm2Msrr, &t, &p).unwrap();
    let spec = generate(Scenario::Fm2Msrr, &t, &p).unwrap();
    let target = common::target(&spec);
    for (e, &(a, b)) in t.edges.iter().enumerate() {
        let cross = lay.cluster_of[a as usize] != lay.cluster_of[b as usize];
        let w = lay.weights[e] * if cross { 2 } else { 1 };
        let (na, nb) = (&t.names[a as usize], &t.names[b as usize]);
        let (x, y) = if na <= nb { (na, nb) } else { (nb, na) };
        assert!(target.links.contains(&(x.clone(), y.clone(), w, w)));
    }
}

fn bfs(t: &Topology, src: u32, allowed: impl Fn(u32) -> bool) -> Vec<Option<u32>> {
    let n = t.names.len();
    let mut dist = vec![None; n];
    dist[src as usize] = Some(0);
    let mut q = std::collections::VecDeque::from([src]);
    while let Some(v) = q.pop_front() {
        for &(a, b) in &t.edges {
            let w = if a == v {
                b
            } else if b == v {
                a
            } else {
                continue;
            };
            if dist[w as usize].is_none() && allowed(w) {
                dist[w as usize] = Some(dist[v as usize].unwrap() + 1);
                q.push_back(w);
            }
        }
    }
    dist
}

#[test]
fn layout_clusters_and_sides() {
    for ts in TOPOLOGIES {
        let t = topo(ts);
        let n = t.names.len();
        let mut deg = vec![0; n];
        for &(a, b) in &t.edges {
            deg[a as usize] += 1;
            deg[b as usize] += 1;
        }
        for sc in [Scenario::Fm2Scrr, Scenario::Fm2Mcrr, Scenario::Mcrr2Fm] {
            let lay = layout(sc, &t, &Params::default()).unwrap();
            let expect_c = if sc.is_multi_cluster() {
                (n / 20).max(2)
            } else {
                1
            };
            assert_eq!(lay.reflectors.len(), expect_c);
            // Reflectors have the highest degrees.
            let min_refl = lay
                .reflectors
                .iter()
                .map(|&r| deg[r as usize])
                .min()
                .unwrap();
            for r in 0..n as u32 {
                if !lay.reflectors.contains(&r) {
                    assert!(deg[r as usize] <= min_refl, "{ts}: {r} beats a reflector");
                }
            }
            let dists: Vec<Vec<Option<u32>>> = lay
                .reflectors
                .iter()
                .map(|&r| bfs(&t, r, |_| true))
                .collect();
            for x in 0..n {
                let best = dists.iter().map(|d| d[x].unwrap()).min().unwrap();
                let c = lay.cluster_of[x] as usize;
                assert_eq!(
                    dists[c][x],
                    Some(best),
                    "{ts}: {x} not in a nearest cluster"
                );
                // Lower reflector id on ties.
                let first = dists.iter().position(|d| d[x] == Some(best)).unwrap();
                assert_eq!(c, first, "{ts}: tie at {x} not broken by lower id");
            }
            assert!(lay.egresses.windows(2).all(|w| w[0] < w[1]));
            assert_eq!(lay.egresses.len(), (n / 10).max(2));
        }
        for egresses in [None, Some(1), Some(2), Some(n)] {
            let p = Params {
                egresses,
                ..Params::default()
            };
            for sc in [Scenario::Acquisition, Scenario::Split] {
                let lay = layout(sc, &t, &p).unwrap();
                assert_eq!(lay.side_of.len(), n);
                for side in [0u8, 1] {
                    let members: Vec<u32> = (0..n as u32)
                        .filter(|&v| lay.side_of[v as usize] == side)
                        .collect();
                    assert!(!members.is_empty(), "{ts}: side {side} empty");
                    let d = bfs(&t, members[0], |v| lay.side_of[v as usize] == side);
                    assert!(
                        members.iter().all(|&v| d[v as usize].is_some()),
                        "{ts}: side {side} not connected"
                    );
                    assert!(
                        lay.egresses
                            .iter()
                            .any(|&e| lay.side_of[e as usize] == side),
                        "{ts}: side {side} has no egress"
                    );
                }
                assert_eq!(lay.side_of[lay.reflectors[0] as usize], 0);
                let k = egresses.unwrap_or((n / 10).max(2)).max(2);
                assert_eq!(lay.egresses.len(), k);
            }
        }
    }
}

fn dijkstra(t: &Topology, w: &[u32], s: u32, banned: Option<u32>) -> Vec<u64> {
    let n = t.names.len();
    let mut dist = vec![u64::MAX; n];
    dist[s as usize] = 0;
    let mut heap = BinaryHeap::from([Reverse((0u64, s))]);
    while let Some(Reverse((d, v))) = heap.pop() {
        if d > dist[v as usize] {
            continue;
        }
        for (e, &(a, b)) in t.edges.iter().enumerate() {
            let x = if a == v {
                b
            } else if b == v {
                a
            } else {
                continue;
            };
            if Some(x) == banned {
                continue;
            }
            let nd = d + u64::from(w[e]);
            if nd < dist[x as usize] {
                dist[x as usize] = nd;
                heap.push(Reverse((nd, x)));
            }
        }
    }
    dist
}

#[test]
fn igp_waypoints_lie_on_every_shortest_path() {
    for ts in TOPOLOGIES {
        let t = topo(ts);
        let id = |name: &str| t.names.iter().position(|n| n == name).unwrap() as u32;
        for sc in [Scenario::DoubleIgp, Scenario::HalveIgp] {
            for seed in 0..4 {
                let p = Params {
                    seed,
                    flows: 8,
                    ..Params::default()
                };
                let lay = layout(sc, &t, &p).unwrap();
                let spec = generate(sc, &t, &p).unwrap();
                let mut seen = BTreeSet::new();
                for prop in &spec.properties {
                    let PropertySpec::Waypoint(wp) = prop else {
                        panic!("{sc}: not a waypoint")
                    };
                    let (s, d, via) = (id(&wp.src), id(wp.dst.as_deref().unwrap()), id(&wp.via));
                    assert!(seen.insert((s, d)), "{sc} on {ts}: flow {s}->{d} twice");
                    assert!(via != s && via != d);
                    let base = dijkstra(&t, &lay.weights, s, None)[d as usize];
                    let without = dijkstra(&t, &lay.weights, s, Some(via))[d as usize];
                    assert!(without > base, "{sc} on {ts}: {via} avoidable on {s}->{d}");
                }
            }
        }
    }
}

#[test]
fn igp_waypoints_on_a_ring_are_exact() {
    // With equal weights on an even ring, opposite routers have two disjoint shortest paths, so
    // no waypoint exists for them; any other pair has a unique path with its interior routers.
    let t = topo("ring:8");
    let p = Params {
        weight_max: 1,
        flows: 20,
        ..Params::default()
    };
    let spec = generate(Scenario::DoubleIgp, &t, &p).unwrap();
    for prop in &spec.properties {
        let PropertySpec::Waypoint(wp) = prop else {
            unreachable!()
        };
        let num = |s: &str| s[1..].parse::<i32>().unwrap();
        let (s, d, v) = (num(&wp.src), num(wp.dst.as_deref().unwrap()), num(&wp.via));
        let gap = (d - s).rem_euclid(8);
        assert_ne!(gap, 4);
        let off = (v - s).rem_euclid(8);
        if gap < 4 {
            assert!(off > 0 && off < gap);
        } else {
            assert!(off > gap);
        }
    }
}

#[test]
fn primary_prefix_waypoint_sources() {
    for ts in TOPOLOGIES {
        let t = topo(ts);
        let n = t.names.len();
        for sc in [
            Scenario::Fm2Scrr,
            Scenario::Scrr2Fm,
            Scenario::Fm2Mcrr,
            Scenario::Mcrr2Fm,
            Scenario::Fm2Msrr,
        ] {
            for egresses in [None, Some(2), Some(3), Some(n)] {
                let p = Params {
                    primary_prefix: true,
                    egresses,
                    ..Params::default()
                };
                let lay = layout(sc, &t, &p).unwrap();
                let primary = lay.primary_egress.unwrap();
                let backup = lay.backup_egress.unwrap();
                assert_eq!((primary, backup), (lay.egresses[0], lay.egresses[1]));
                let spec = generate(sc, &t, &p).unwrap();
                let mut got = BTreeSet::new();
                for prop in &spec.properties {
                    if let PropertySpec::Waypoint(wp) = prop {
                        assert_eq!(wp.prefix.as_deref(), Some("primary"));
                        assert_eq!(wp.via, t.names[primary as usize]);
                        got.insert(wp.src.clone());
                    }
                }
                // Clusters by their members (reflector included), recomputed here from the
                // layout's cluster indices.
                let cluster_of = &lay.cluster_of;
                let members = |c: u32| (0..n).filter(move |&x| cluster_of[x] == c);
                let expect: BTreeSet<String> = (0..n)
                    .filter(|&x| {
                        let c = lay.cluster_of[x];
                        let has_primary = members(c).any(|y| y as u32 == primary);
                        let has_backup = members(c).any(|y| y as u32 == backup);
                        x as u32 != backup && (has_primary || !has_backup)
                    })
                    .map(|x| t.names[x].clone())
                    .collect();
                assert_eq!(got, expect, "{sc} on {ts} with {egresses:?}");
                if !sc.is_multi_cluster() {
                    assert_eq!(got.len(), n - 1);
                }
                // `primary` is announced by the primary egress with local preference 200 and the
                // backup egress with 100, by no one else.
                let mut announcers: Vec<(&str, u32)> = spec
                    .external
                    .iter()
                    .filter(|e| e.prefix == "primary")
                    .map(|e| (e.router.as_str(), e.local_pref))
                    .collect();
                announcers.sort_unstable();
                let mut want = vec![
                    (t.names[primary as usize].as_str(), 200),
                    (t.names[backup as usize].as_str(), 100),
                ];
                want.sort_unstable();
                assert_eq!(announcers, want, "{sc} on {ts} with {egresses:?}");
            }
            // One egress cannot provide a primary and a backup.
            let p = Params {
                primary_prefix: true,
                egresses: Some(1),
                ..Params::default()
            };
            let err = generate(sc, &t, &p).unwrap_err().to_string();
            assert!(err.contains("primary_prefix"), "{sc} on {ts}: {err}");
            assert!(layout(sc, &t, &p).is_err());
        }
    }
}

/// `waypoints_only` changes the property list only: the same instance as with `primary_prefix`
/// alone, without the reachability properties; the waypoint properties are the same entries in
/// the same order.
#[test]
fn waypoints_only_keeps_everything_but_reachability() {
    let mut compared = 0;
    for ts in TOPOLOGIES {
        let t = topo(ts);
        for sc in Scenario::ALL {
            if sc.is_igp() || sc.is_two_sided() || sc.is_rehome() {
                continue;
            }
            for shared_prefix in [false, true] {
                let full = Params {
                    primary_prefix: true,
                    shared_prefix,
                    ..Params::default()
                };
                let only = Params {
                    waypoints_only: true,
                    ..full.clone()
                };
                let ctx = format!("{sc} on {ts}, shared_prefix {shared_prefix}");
                let a = generate(sc, &t, &full).unwrap();
                let b = generate(sc, &t, &only).unwrap();
                assert_eq!(layout(sc, &t, &full), layout(sc, &t, &only), "{ctx}");
                assert_eq!(a.routers, b.routers, "{ctx}");
                assert_eq!(a.links, b.links, "{ctx}");
                assert_eq!(a.ibgp, b.ibgp, "{ctx}");
                assert_eq!(a.external, b.external, "{ctx}");
                assert_eq!(a.updates, b.updates, "{ctx}");
                let waypoints: Vec<&PropertySpec> = a
                    .properties
                    .iter()
                    .filter(|p| matches!(p, PropertySpec::Waypoint(_)))
                    .collect();
                assert!(!waypoints.is_empty(), "{ctx}");
                assert!(a.properties.len() > waypoints.len(), "{ctx}");
                assert_eq!(b.properties.iter().collect::<Vec<_>>(), waypoints, "{ctx}");
                compared += 1;
            }
        }
        // Without `primary_prefix` there is nothing to keep: a parameter error naming the flag.
        let p = Params {
            waypoints_only: true,
            ..Params::default()
        };
        let err = generate(Scenario::Fm2Msrr, &t, &p).unwrap_err().to_string();
        assert!(err.contains("--primary-prefix"), "{err}");
        assert!(layout(Scenario::Fm2Msrr, &t, &p).is_err());
    }
    assert_eq!(compared, TOPOLOGIES.len() * 5 * 2);
}

#[test]
fn two_sided_properties_stay_on_their_side() {
    let t = topo("ba:30:2");
    for sc in [Scenario::Acquisition, Scenario::Split] {
        let p = Params {
            egresses: Some(5),
            ..Params::default()
        };
        let lay = layout(sc, &t, &p).unwrap();
        let spec = generate(sc, &t, &p).unwrap();
        let id = |name: &str| t.names.iter().position(|n| n == name).unwrap();
        for prop in &spec.properties {
            let PropertySpec::Reachability(r) = prop else {
                panic!()
            };
            let e = id(r.prefix.as_deref().unwrap().strip_prefix("p-").unwrap());
            assert_eq!(lay.side_of[id(&r.src)], lay.side_of[e]);
        }
        // Acquisition starts with the A-B links absent, split ends that way.
        let link_updates = spec
            .updates
            .iter()
            .filter(|u| matches!(u.deltas[0], Delta::AddLink(_) | Delta::RemoveLink(_)))
            .count();
        let cross = t
            .edges
            .iter()
            .filter(|&&(a, b)| lay.side_of[a as usize] != lay.side_of[b as usize])
            .count();
        assert_eq!(link_updates, cross);
        assert!(cross > 0);
    }
}

#[test]
fn layout_of_igp_scenarios_has_only_weights() {
    let t = topo("abilene");
    let lay = layout(Scenario::DoubleIgp, &t, &Params::default()).unwrap();
    assert!(lay.reflectors.is_empty() && lay.cluster_of.is_empty() && lay.egresses.is_empty());
    assert!(lay.side_of.is_empty() && lay.primary_egress.is_none());
    assert_eq!(lay.weights.len(), t.edges.len());
    assert!(lay.weights.iter().all(|&w| (1..=100).contains(&w)));
    // All scenarios share the weights of a seed.
    for sc in Scenario::ALL {
        assert_eq!(
            layout(sc, &t, &Params::default()).unwrap().weights,
            lay.weights
        );
    }
}

#[test]
fn halve_igp_starts_from_doubled_weights() {
    let t = topo("grid:4x4");
    let p = Params::default();
    let lay = layout(Scenario::HalveIgp, &t, &p).unwrap();
    let spec = generate(Scenario::HalveIgp, &t, &p).unwrap();
    for (l, w) in spec.links.iter().zip(&lay.weights) {
        assert_eq!(l.weight, Some(2 * w));
    }
}

/// `fm2mcrr-rehome` is `fm2mcrr` for the same seed plus the eBGP moves: same layout, same
/// sessions and session updates, same properties; every egress's route moves to its new edge
/// router, which is an ordinary router of the same cluster without eBGP, chosen by the rule of
/// `new_edges` (nearest by hops among those, each chosen once).
#[test]
fn rehome_is_fm2mcrr_plus_moved_ebgp_sessions() {
    let mut moves = 0;
    for ts in TOPOLOGIES {
        let t = topo(ts);
        let n = t.names.len();
        for seed in 0..3 {
            for egresses in [None, Some(2)] {
                let p = Params {
                    seed,
                    egresses,
                    ..Params::default()
                };
                let ctx = format!("{ts} seed {seed} egresses {egresses:?}");
                let mc = layout(Scenario::Fm2Mcrr, &t, &p).unwrap();
                let re = layout(Scenario::Fm2McrrRehome, &t, &p).unwrap();
                assert!(mc.new_edges.is_empty());
                assert_eq!(re.new_edges.len(), re.egresses.len(), "{ctx}");
                let mut same = re.clone();
                same.new_edges.clear();
                assert_eq!(same, mc, "{ctx}: layout differs from fm2mcrr");

                let refl = |x: u32| re.reflectors.contains(&x);
                let egress = |x: u32| re.egresses.contains(&x);
                let distinct: BTreeSet<u32> = re.new_edges.iter().copied().collect();
                assert_eq!(distinct.len(), re.new_edges.len(), "{ctx}: shared new edge");
                for (&o, &e) in re.egresses.iter().zip(&re.new_edges) {
                    assert!(
                        !refl(e) && !egress(e),
                        "{ctx}: {e} is not an ordinary router"
                    );
                    assert_eq!(
                        re.cluster_of[o as usize], re.cluster_of[e as usize],
                        "{ctx}"
                    );
                    // Nearest among the eligible routers of the cluster (eligible: ordinary and
                    // not taken by an earlier egress).
                    let d = bfs(&t, o, |_| true);
                    let taken: BTreeSet<u32> = re
                        .egresses
                        .iter()
                        .zip(&re.new_edges)
                        .take_while(|&(&x, _)| x != o)
                        .map(|(_, &y)| y)
                        .collect();
                    let nearest = (0..n as u32)
                        .filter(|&v| {
                            v != o
                                && !refl(v)
                                && !egress(v)
                                && !taken.contains(&v)
                                && re.cluster_of[v as usize] == re.cluster_of[o as usize]
                        })
                        .map(|v| d[v as usize].unwrap())
                        .min()
                        .unwrap();
                    assert_eq!(
                        d[e as usize],
                        Some(nearest),
                        "{ctx}: {e} not nearest to {o}"
                    );
                    moves += 1;
                }

                let a = generate(Scenario::Fm2Mcrr, &t, &p).unwrap();
                let b = generate(Scenario::Fm2McrrRehome, &t, &p).unwrap();
                assert_eq!(a.links, b.links, "{ctx}");
                assert_eq!(a.ibgp, b.ibgp, "{ctx}");
                assert_eq!(a.external, b.external, "{ctx}");
                assert_eq!(a.properties, b.properties, "{ctx}");
                let k = a.updates.len();
                assert_eq!(a.updates, b.updates[..k], "{ctx}: session updates differ");
                let (ta, tb) = (common::target(&a), common::target(&b));
                assert_eq!(ta.links, tb.links, "{ctx}");
                assert_eq!(ta.sessions, tb.sessions, "{ctx}");
                let name = |x: u32| t.names[x as usize].clone();
                let expect: BTreeSet<(String, String, u32, u32, u8, u32)> = re
                    .egresses
                    .iter()
                    .zip(&re.new_edges)
                    .map(|(&o, &e)| (name(e), format!("p-{}", name(o)), 100, 0, 0, 0))
                    .collect();
                assert_eq!(tb.externals, expect, "{ctx}: routes not moved");
                for (i, u) in b.updates[k..].iter().enumerate() {
                    assert_eq!(u.deltas.len(), 1, "{ctx}");
                    let half = re.egresses.len();
                    match (&u.deltas[0], i < half) {
                        (Delta::AddExternal(_), true) => assert!(u.id.starts_with("up-")),
                        (Delta::RemoveExternal(_), false) => assert!(u.id.starts_with("down-")),
                        other => panic!("{ctx}: unexpected {} {other:?}", u.id),
                    }
                }
            }
        }
    }
    assert!(moves > 0);
}

#[test]
fn rehome_rejects_the_prefix_options() {
    let t = topo("ba:30:2");
    for p in [
        Params {
            shared_prefix: true,
            ..Params::default()
        },
        Params {
            primary_prefix: true,
            ..Params::default()
        },
    ] {
        assert!(generate(Scenario::Fm2McrrRehome, &t, &p).is_err(), "{p:?}");
        assert!(layout(Scenario::Fm2McrrRehome, &t, &p).is_err(), "{p:?}");
    }
}
