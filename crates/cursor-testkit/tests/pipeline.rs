//! `analyze` and `synthesize` against the brute force, determinism across thread counts, and
//! the error cases.

use cursor_core::igp::Graph;
use cursor_core::{analyze, synthesize, Corner, Error, Options, Output, UnsafeInstance};
use cursor_model::spec::{Delta, Dst, ExternalSpec, LinkSpec, PropertySpec, UpdateSpec};
use cursor_model::{Network, Spec};
use cursor_rules::Lit;
use cursor_testkit::brute::{assignment, keep_safe_at_corners, prefix_assignment, violated};
use cursor_testkit::gen::{random_network, GenConfig};
use cursor_testkit::Rng;

fn clause_true(c: &[Lit], a: &[bool]) -> bool {
    c.iter().all(|l| a[l.update() as usize] == l.is_positive())
}

fn opts(threads: usize, ecmp: bool) -> Options {
    Options {
        threads,
        ecmp,
        // Random networks: cyclic stringent rules are counted, not handed to the exact search.
        fallback: false,
        ..Options::default()
    }
}

#[test]
fn analyze_matches_brute_force() {
    const INSTANCES: usize = 3000;
    let mut rng = Rng::new(0xa7a1_7515);
    let cfg = GenConfig::default();
    let (mut safe, mut unsafe_count, mut checks) = (0usize, 0usize, 0usize);
    for it in 0..INSTANCES {
        let net = random_network(&mut rng, &cfg);
        let ecmp = it % 3 != 2;
        let g = Graph::from_network(&net);
        let nu = net.num_updates();
        let an = analyze(&net, &opts(1 + it % 2, ecmp)).unwrap();
        let lo = vec![false; nu];
        let hi = vec![true; nu];
        let mut expect_unsafe = Vec::new();
        for (i, p) in net.properties.iter().enumerate() {
            if violated(&net, &g, &lo, p, ecmp) {
                expect_unsafe.push(UnsafeInstance {
                    instance: i,
                    corner: Corner::Initial,
                });
            }
            if violated(&net, &g, &hi, p, ecmp) {
                expect_unsafe.push(UnsafeInstance {
                    instance: i,
                    corner: Corner::Target,
                });
            }
        }
        assert_eq!(an.unsafe_instances, expect_unsafe, "instance {it}");
        // Clauses are grouped by instance, in instance order.
        let provs: Vec<u32> = (0..an.clauses.len())
            .map(|c| an.clauses.provenance(c))
            .collect();
        assert!(provs.windows(2).all(|w| w[0] <= w[1]));
        for (i, p) in net.properties.iter().enumerate() {
            if expect_unsafe.iter().any(|u| u.instance == i) {
                unsafe_count += 1;
                assert!(!provs.contains(&(i as u32)), "unsafe instance with clauses");
                continue;
            }
            safe += 1;
            for mask in 0..(1u64 << nu) {
                let a = assignment(nu, mask);
                let by_clause = (0..an.clauses.len()).any(|c| {
                    an.clauses.provenance(c) == i as u32 && clause_true(an.clauses.clause(c), &a)
                });
                assert_eq!(
                    by_clause,
                    violated(&net, &g, &a, p, ecmp),
                    "instance {it}: {} (ecmp {ecmp}) at {a:?}",
                    net.describe_property(p)
                );
                checks += 1;
            }
        }
    }
    eprintln!(
        "analyze: {INSTANCES} networks, {safe} safe and {unsafe_count} unsafe property instances, {checks} assignment checks"
    );
}

/// Walks the sequence and checks every property concretely at every prefix.
fn check_output(net: &Network, out: &Output, ecmp: bool) {
    let g = Graph::from_network(net);
    let nu = net.num_updates();
    assert_eq!(out.sequence.len(), nu);
    let mut sorted = out.sequence.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, (0..nu as u32).collect::<Vec<_>>());
    for k in 0..=nu {
        let a = prefix_assignment(nu, &out.sequence, k);
        for p in &net.properties {
            assert!(
                !violated(net, &g, &a, p, ecmp),
                "{} violated after {k} updates of {:?}",
                net.describe_property(p),
                out.sequence
            );
        }
    }
}

#[test]
fn synthesize_end_to_end() {
    const INSTANCES: usize = 20_000;
    let mut rng = Rng::new(0x5e9_0e7d);
    let many = GenConfig {
        max_properties: 16,
        ..GenConfig::default()
    };
    let cfgs = [
        many,
        GenConfig {
            max_weight: 4,
            ..many
        },
        GenConfig {
            existence_changes: false,
            ..many
        },
    ];
    let (mut ok, mut cyclic, mut nontrivial) = (0usize, 0usize, 0usize);
    for it in 0..INSTANCES {
        let ecmp = it % 4 != 3;
        let net = keep_safe_at_corners(&random_network(&mut rng, &cfgs[it % cfgs.len()]), ecmp);
        match synthesize(&net, &opts(1, ecmp)) {
            Ok(out) => {
                check_output(&net, &out, ecmp);
                ok += 1;
                if !out.clauses.is_empty() {
                    nontrivial += 1;
                }
            }
            Err(Error::NoStringentOrder { .. }) => cyclic += 1,
            Err(e) => panic!("instance {it}: {}", e.describe(&net)),
        }
    }
    eprintln!(
        "synthesize: {INSTANCES} networks, {ok} sequences checked ({nontrivial} with clauses), {cyclic} without a stringent order"
    );
    assert!(
        nontrivial > INSTANCES / 10,
        "too few instances exercise the rules"
    );
}

#[test]
fn output_does_not_depend_on_thread_count() {
    const INSTANCES: usize = 300;
    let mut rng = Rng::new(0x7_4ead5);
    let cfg = GenConfig {
        max_properties: 12,
        ..GenConfig::default()
    };
    for it in 0..INSTANCES {
        let net = random_network(&mut rng, &cfg);
        let ecmp = it % 2 == 0;
        let a1 = analyze(&net, &opts(1, ecmp)).unwrap();
        let a4 = analyze(&net, &opts(4, ecmp)).unwrap();
        assert_eq!(a1.clauses, a4.clauses, "instance {it}");
        assert_eq!(a1.unsafe_instances, a4.unsafe_instances);
        let safe = keep_safe_at_corners(&net, ecmp);
        let s1 = synthesize(&safe, &opts(1, ecmp));
        let s4 = synthesize(&safe, &opts(4, ecmp));
        match (s1, s4) {
            (Ok(o1), Ok(o4)) => {
                assert_eq!(o1.levels, o4.levels);
                assert_eq!(o1.sequence, o4.sequence);
                assert_eq!(o1.clauses, o4.clauses);
            }
            (Err(e1), Err(e4)) => assert_eq!(e1, e4),
            (r1, r4) => panic!("instance {it}: {:?} vs {:?}", r1.is_ok(), r4.is_ok()),
        }
        // Task failures under a tight node budget are reported identically: the first failing
        // task in task order.
        let tight = |threads| Options {
            max_bdd_nodes: 2 + it % 40,
            ..opts(threads, ecmp)
        };
        assert_eq!(
            analyze(&net, &tight(1)).err(),
            analyze(&net, &tight(4)).err(),
            "instance {it}"
        );
        // Unsafe networks fail identically too.
        assert_eq!(
            synthesize(&net, &opts(1, ecmp)).err(),
            synthesize(&net, &opts(4, ecmp)).err()
        );
    }
}

/// Prefix destinations used to be rejected; they now run through the BGP executor. R2 learns
/// `d` over eBGP but has no iBGP session, so R1 never learns it: violated at both corners.
#[test]
fn prefix_destination_runs_bgp() {
    let mut spec = Spec::new(["R1", "R2"]);
    spec.links.push(LinkSpec::new("R1", "R2", 1));
    spec.external.push(ExternalSpec::new("R2", "d"));
    spec.properties
        .push(PropertySpec::reachability("R1", Dst::router("R2")));
    spec.properties
        .push(PropertySpec::reachability("R1", Dst::prefix("d")));
    spec.properties
        .push(PropertySpec::reachability("R2", Dst::prefix("d")));
    let net = Network::from_spec(&spec).unwrap();
    let both = vec![
        UnsafeInstance {
            instance: 1,
            corner: Corner::Initial,
        },
        UnsafeInstance {
            instance: 1,
            corner: Corner::Target,
        },
    ];
    let an = analyze(&net, &Options::default()).unwrap();
    assert_eq!(an.unsafe_instances, both);
    assert_eq!(an.stats.bgp_classes, 1);
    assert_eq!(
        synthesize(&net, &Options::default()),
        Err(Error::Unsafe { instances: both })
    );
}

/// Two triangles whose waypoint properties need the two updates in opposite orders.
///
/// Triangle 1 (destination R1, source R3, waypoint R2): R3-R1 10 (`a`: 20), R3-R2 4 (`b`: 14),
/// R2-R1 5. Through R2 costs 9 or 19, directly 10 or 20: violated exactly in `b AND NOT a`.
/// Triangle 2 (destination R4, source R6, waypoint R5) has the roles of `a` and `b` swapped:
/// violated in `a AND NOT b`. Stringent rules: `a` before `b` and `b` before `a`.
#[test]
fn cyclic_rules_are_reported() {
    let mut spec = Spec::new(["R1", "R2", "R3", "R4", "R5", "R6"]);
    for (a, b, w) in [
        ("R3", "R1", 10),
        ("R3", "R2", 4),
        ("R2", "R1", 5),
        ("R6", "R4", 10),
        ("R6", "R5", 4),
        ("R5", "R4", 5),
        ("R1", "R4", 100),
    ] {
        spec.links.push(LinkSpec::new(a, b, w));
    }
    spec.updates.push(UpdateSpec::new(
        "a",
        vec![
            Delta::set_weight("R3", "R1", 20),
            Delta::set_weight("R6", "R5", 14),
        ],
    ));
    spec.updates.push(UpdateSpec::new(
        "b",
        vec![
            Delta::set_weight("R3", "R2", 14),
            Delta::set_weight("R6", "R4", 20),
        ],
    ));
    spec.properties
        .push(PropertySpec::waypoint("R3", Dst::router("R1"), "R2"));
    spec.properties
        .push(PropertySpec::waypoint("R6", Dst::router("R4"), "R5"));
    let net = Network::from_spec(&spec).unwrap();
    let an = analyze(&net, &Options::default()).unwrap();
    assert!(an.unsafe_instances.is_empty());
    let clauses: Vec<(Vec<Lit>, u32)> = an.clauses.iter().map(|(c, p)| (c.to_vec(), p)).collect();
    assert_eq!(
        clauses,
        vec![
            (vec![Lit::neg(0), Lit::pos(1)], 0),
            (vec![Lit::pos(0), Lit::neg(1)], 1)
        ]
    );
    // The level-based synthesis only: this hand-written network is not handed to the exact
    // search (tests of the fallback use generated networks).
    let level_based = Options {
        fallback: false,
        ..Options::default()
    };
    match synthesize(&net, &level_based) {
        Err(Error::NoStringentOrder {
            updates,
            clauses,
            instances,
        }) => {
            assert_eq!(updates, vec![0, 1]);
            assert_eq!(clauses.len(), 2);
            let mut inst = instances.clone();
            inst.sort_unstable();
            assert_eq!(inst, vec![0, 1]);
            let e = synthesize(&net, &level_based).unwrap_err();
            let text = e.describe(&net).to_string();
            assert!(text.contains("a before b"), "{text}");
        }
        other => panic!("expected a cycle, got {other:?}"),
    }
}
