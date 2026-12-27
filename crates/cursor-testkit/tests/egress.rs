//! `Options::egress_waypoints`: a waypoint instance towards a prefix whose waypoint announces a
//! route of the prefix (in any configuration) is violated exactly where the source selects a
//! route through another egress. Checked against a brute-force reference of that reading, for
//! `analyze`, `analyze_for_synthesis` and `synthesize`, with skipping on and off.
//!
//! The brute force enumerates configuration states; it runs only on instances of at most 10
//! updates (design.md, ground rule 1).

use cursor_core::igp::Graph;
use cursor_core::{
    analyze, analyze_for_synthesis, synthesize, Corner, Error, Options, Output, UnsafeInstance,
};
use cursor_model::{Network, Property, PropertyKind, Target};
use cursor_rules::{ClauseDb, Lit};
use cursor_testkit::brute::{assignment, keep_safe_at_corners, prefix_assignment, State};
use cursor_testkit::gen::{random_bgp_network, BgpGenConfig};
use cursor_testkit::Rng;

fn clause_true(c: &[Lit], a: &[bool]) -> bool {
    c.iter().all(|l| a[l.update() as usize] == l.is_positive())
}

fn any_true(db: &ClauseDb, a: &[bool]) -> bool {
    db.iter().any(|(c, _)| clause_true(c, a))
}

fn opts(threads: usize, ecmp: bool, skip_covered: bool, egress_waypoints: bool) -> Options {
    Options {
        threads,
        ecmp,
        skip_covered,
        egress_waypoints,
        // Random networks: cyclic stringent rules are counted, not handed to the exact search.
        fallback: false,
        ..Options::default()
    }
}

/// The configurations of `tests/lazy.rs`: waypoint instances at routers that announce the
/// prefix (the preferred-egress structure of `primary`) and at random routers, which mostly do
/// not; waypoint, reachability and multi-path instances towards routers as well. The last one,
/// with few routers, makes the path to the backup egress pass the waypoint more often, where
/// the two readings differ.
fn configs() -> [BgpGenConfig; 4] {
    let d = BgpGenConfig {
        primary: true,
        ..BgpGenConfig::default()
    };
    [
        d,
        BgpGenConfig {
            existence_changes: false,
            ..d
        },
        BgpGenConfig {
            max_weight: 2,
            max_properties: 12,
            ..d
        },
        BgpGenConfig {
            max_routers: 5,
            max_weight: 3,
            ..d
        },
    ]
}

/// Read by egress, decided from the model: a waypoint instance towards a prefix that has an
/// announcement at the waypoint, whatever its presence.
fn read_by_egress(net: &Network, p: &Property) -> bool {
    match (p.kind, p.dst) {
        (PropertyKind::Waypoint { via }, Target::Prefix(x)) => net
            .externals
            .iter()
            .any(|e| e.prefix == x && e.router == via),
        _ => false,
    }
}

/// The egress reading in one configuration: an instance read by egress is violated iff its
/// source is not the waypoint and selects a route whose egress is another router; every other
/// instance as the default reading says.
fn egress_violated(net: &Network, st: &mut State<'_>, p: &Property) -> bool {
    if !read_by_egress(net, p) {
        return st.violated(p);
    }
    let (PropertyKind::Waypoint { via }, Target::Prefix(x)) = (p.kind, p.dst) else {
        unreachable!()
    };
    if p.src == via {
        return false;
    }
    match st.selection(x)[2 * p.src as usize + 1] {
        Some(f) => net.externals[f as usize].router != via,
        None => false,
    }
}

/// The instances violated at a corner under the egress reading, ascending.
fn reference_unsafe(net: &Network, g: &Graph, ecmp: bool) -> Vec<UnsafeInstance> {
    let nu = net.num_updates();
    let mut lo = State::new(net, g, &vec![false; nu], ecmp);
    let mut hi = State::new(net, g, &vec![true; nu], ecmp);
    let mut out = Vec::new();
    for (i, p) in net.properties.iter().enumerate() {
        for (st, corner) in [(&mut lo, Corner::Initial), (&mut hi, Corner::Target)] {
            if egress_violated(net, st, p) {
                out.push(UnsafeInstance {
                    instance: i,
                    corner,
                });
            }
        }
    }
    out
}

/// Keeps only the instances that hold at both corners under the egress reading.
fn keep_egress_safe_at_corners(net: &Network, ecmp: bool) -> Network {
    let g = Graph::from_network(net);
    let bad: Vec<usize> = reference_unsafe(net, &g, ecmp)
        .iter()
        .map(|u| u.instance)
        .collect();
    let mut out = net.clone();
    let mut i = 0;
    out.properties.retain(|_| {
        i += 1;
        !bad.contains(&(i - 1))
    });
    out
}

/// Walks the sequence: every instance holds at each prefix under both readings.
fn check_output(net: &Network, g: &Graph, out: &Output, ecmp: bool) {
    let nu = net.num_updates();
    let mut sorted = out.sequence.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, (0..nu as u32).collect::<Vec<_>>());
    for k in 0..=nu {
        let a = prefix_assignment(nu, &out.sequence, k);
        let mut st = State::new(net, g, &a, ecmp);
        for p in &net.properties {
            let what = net.describe_property(p);
            assert!(
                !egress_violated(net, &mut st, p),
                "{what} violated (egress reading) after {k} updates of {:?}",
                out.sequence
            );
            assert!(
                !st.violated(p),
                "{what} violated (default reading) after {k} updates of {:?}",
                out.sequence
            );
        }
    }
}

#[derive(Default, Debug)]
struct Counts {
    networks: usize,
    unsafe_networks: usize,
    /// Instances read by egress.
    by_egress: usize,
    /// Of those, with a violation that differs from the default one in some state.
    differing: usize,
    /// Of those, in networks without unsafe instances (where the clauses are checked).
    differing_in_safe: usize,
    /// Of those, violated at a corner under the egress reading only.
    unsafe_only_by_egress: usize,
    /// Waypoint instances towards prefixes that are not read by egress.
    prefix_waypoints_not_by_egress: usize,
    /// Waypoint instances towards routers.
    router_waypoints: usize,
    /// Reachability and multi-path instances.
    other: usize,
    deferred: usize,
    covered: usize,
    sequences: usize,
    cyclic: usize,
    state_checks: usize,
}

/// The option computes its definition: unsafe instances, clauses and sequences against the
/// brute-force reference of the egress reading, with skipping on and off; the default reading
/// is contained in it in every state; sequences are also safe under the default reading.
#[test]
fn egress_reading_matches_its_definition() {
    const INSTANCES: usize = 6000;
    let mut rng = Rng::new(0xe9_7e55);
    let cfgs = configs();
    let mut n = Counts::default();
    for it in 0..INSTANCES {
        let ecmp = it % 3 != 2;
        // Every configuration with every filter below.
        let net = random_bgp_network(&mut rng, &cfgs[it / 4 % cfgs.len()]);
        // Unfiltered networks and networks safe at the corners under the default reading
        // exercise the unsafe reports (among them instances unsafe under the egress reading
        // only); the others, safe under the egress reading, exercise the clauses.
        let net = match it % 4 {
            0 => net,
            1 => keep_safe_at_corners(&net, ecmp),
            _ => keep_egress_safe_at_corners(&net, ecmp),
        };
        let g = Graph::from_network(&net);
        let nu = net.num_updates();
        n.networks += 1;

        let by_egress: Vec<bool> = net
            .properties
            .iter()
            .map(|p| read_by_egress(&net, p))
            .collect();
        for (p, &e) in net.properties.iter().zip(&by_egress) {
            match (p.kind, p.dst, e) {
                (_, _, true) => n.by_egress += 1,
                (PropertyKind::Waypoint { .. }, Target::Prefix(_), false) => {
                    n.prefix_waypoints_not_by_egress += 1
                }
                (PropertyKind::Waypoint { .. }, Target::Router(_), _) => n.router_waypoints += 1,
                _ => n.other += 1,
            }
        }
        let num_by_egress = by_egress.iter().filter(|&&e| e).count();

        let want_unsafe = reference_unsafe(&net, &g, ecmp);
        let an = analyze(&net, &opts(1, ecmp, true, true)).unwrap();
        assert_eq!(an.unsafe_instances, want_unsafe, "instance {it}");
        assert_eq!(an.stats.egress_waypoint_instances, num_by_egress);
        assert_eq!(an.stats.deferred_instances, 0);
        let mut runs = Vec::new();
        for skip in [true, false] {
            let lazy = analyze_for_synthesis(&net, &opts(1, ecmp, skip, true)).unwrap();
            assert_eq!(
                lazy.unsafe_instances, want_unsafe,
                "instance {it}, skip {skip}"
            );
            assert_eq!(lazy.stats.egress_waypoint_instances, num_by_egress);
            if skip {
                n.deferred += lazy.stats.deferred_instances;
                n.covered += lazy.stats.covered_instances;
            } else {
                assert_eq!(lazy.stats.deferred_instances, 0);
            }
            let out = synthesize(&net, &opts(1, ecmp, skip, true));
            match &out {
                Err(Error::Unsafe { instances }) => {
                    assert_eq!(instances, &want_unsafe, "instance {it}, skip {skip}")
                }
                _ => assert!(want_unsafe.is_empty(), "instance {it}, skip {skip}"),
            }
            runs.push((lazy, out));
        }

        // Every state: the default reading implies the egress reading, per instance; without
        // unsafe instances, some clause is true iff some instance is violated (egress reading).
        let mut differs = vec![false; net.properties.len()];
        for m in 0..1u64 << nu {
            let a = assignment(nu, m);
            let mut st = State::new(&net, &g, &a, ecmp);
            let mut any = false;
            for (i, p) in net.properties.iter().enumerate() {
                let e = egress_violated(&net, &mut st, p);
                let d = st.violated(p);
                assert!(
                    !d || e,
                    "instance {it}: {} violated by default only at {a:?}",
                    net.describe_property(p)
                );
                differs[i] |= d != e;
                any |= e;
            }
            if want_unsafe.is_empty() {
                assert_eq!(any_true(&an.clauses, &a), any, "instance {it} at {a:?}");
                for (lazy, out) in &runs {
                    assert_eq!(any_true(&lazy.clauses, &a), any, "instance {it} at {a:?}");
                    if let Ok(out) = out {
                        assert_eq!(any_true(&out.clauses, &a), any, "instance {it} at {a:?}");
                    }
                }
            }
            n.state_checks += 1;
        }
        for (i, &d) in differs.iter().enumerate() {
            assert!(
                !d || by_egress[i],
                "instance {it}: {} changed although it is not read by egress",
                net.describe_property(&net.properties[i])
            );
            n.differing += usize::from(d);
            n.differing_in_safe += usize::from(d && want_unsafe.is_empty());
        }
        // Unsafe at a corner under the egress reading only.
        let mut lo = State::new(&net, &g, &vec![false; nu], ecmp);
        let mut hi = State::new(&net, &g, &vec![true; nu], ecmp);
        for (i, p) in net.properties.iter().enumerate() {
            let only = |st: &mut State<'_>| egress_violated(&net, st, p) && !st.violated(p);
            if by_egress[i] && (only(&mut lo) || only(&mut hi)) {
                n.unsafe_only_by_egress += 1;
            }
        }
        if !want_unsafe.is_empty() {
            n.unsafe_networks += 1;
            continue;
        }
        for (_, out) in &runs {
            match out {
                Ok(out) => {
                    check_output(&net, &g, out, ecmp);
                    n.sequences += 1;
                }
                Err(Error::NoStringentOrder { .. }) => n.cyclic += 1,
                Err(e) => panic!("instance {it}: {}", e.describe(&net)),
            }
        }
    }
    eprintln!("egress reading: {n:?}");
    // The feature must stay exercised: instances read by egress whose violation differs from
    // the default one, some of them unsafe only under the egress reading, and waypoint
    // instances that are not read by egress next to them.
    assert!(n.differing > 200 && n.differing_in_safe > 50, "{n:?}");
    assert!(n.unsafe_only_by_egress > 100, "{n:?}");
    assert!(n.prefix_waypoints_not_by_egress > 500, "{n:?}");
    assert!(n.router_waypoints > 100 && n.other > 1000, "{n:?}");
    assert!(n.deferred > 100 && n.sequences > 1000, "{n:?}");
}

/// The option is off by default, and off it reads nothing by egress.
#[test]
fn off_by_default() {
    assert!(!Options::default().egress_waypoints);
    let mut rng = Rng::new(0x0ff_0ff);
    let cfg = configs()[0];
    let mut seen = 0;
    for _ in 0..200 {
        let net = random_bgp_network(&mut rng, &cfg);
        if !net.properties.iter().any(|p| read_by_egress(&net, p)) {
            continue;
        }
        seen += 1;
        let d = analyze(&net, &Options::default()).unwrap();
        assert_eq!(d.stats.egress_waypoint_instances, 0);
        let s = analyze_for_synthesis(&net, &Options::default()).unwrap();
        assert_eq!(s.stats.egress_waypoint_instances, 0);
    }
    assert!(seen > 50, "{seen}");
}

/// Everything but `stats` is the same for 1 and 4 threads with the option on, with skipping on
/// and off.
#[test]
fn egress_output_does_not_depend_on_thread_count() {
    const INSTANCES: usize = 2000;
    let mut rng = Rng::new(0xe9_7e56);
    let cfgs = configs();
    let mut compared = 0usize;
    for it in 0..INSTANCES {
        let ecmp = it % 2 == 0;
        let net = random_bgp_network(&mut rng, &cfgs[it / 4 % cfgs.len()]);
        let net = if it % 4 == 0 {
            net
        } else {
            keep_egress_safe_at_corners(&net, ecmp)
        };
        if !net.properties.iter().any(|p| read_by_egress(&net, p)) {
            continue;
        }
        for skip in [true, false] {
            let a1 = analyze_for_synthesis(&net, &opts(1, ecmp, skip, true)).unwrap();
            let a4 = analyze_for_synthesis(&net, &opts(4, ecmp, skip, true)).unwrap();
            assert_eq!(a1.clauses, a4.clauses, "instance {it}");
            assert_eq!(a1.unsafe_instances, a4.unsafe_instances, "instance {it}");
            let o1 = synthesize(&net, &opts(1, ecmp, skip, true));
            let o4 = synthesize(&net, &opts(4, ecmp, skip, true));
            match (o1, o4) {
                (Ok(x), Ok(y)) => assert_eq!(
                    (x.levels, x.sequence, x.clauses),
                    (y.levels, y.sequence, y.clauses),
                    "instance {it}"
                ),
                (Err(x), Err(y)) => assert_eq!(x, y, "instance {it}"),
                (x, y) => panic!("instance {it}: {:?} vs {:?}", x.is_ok(), y.is_ok()),
            }
        }
        compared += 1;
    }
    eprintln!("egress determinism: {compared} networks compared");
    assert!(compared > 500, "{compared}");
}
