//! The scenarios of `cursor-scenarios` on small topologies: no end configuration is
//! unsafe, `synthesize` succeeds, and the returned sequence passes a concrete check (plain
//! Dijkstra and plain BiNode) at each of its `n + 1` prefixes. This walks the sequence only,
//! linear in `n`; it is test code (design.md, ground rule 1).
//!
//! Exception: `double-igp` and `halve-igp` with five flows may give cyclic stringent rules (see
//! `check`). The exact search on the A-B rules then decides: it finds an order, checked like any
//! other, or reports that none exists. With the default of one flow the stringent rules must be
//! acyclic.

use cursor_core::igp::Graph;
use cursor_core::{analyze, synthesize, Error, Options};
use cursor_model::{Network, PropertyKind, Target};
use cursor_scenarios::{generate, layout, topology, Layout, Params, Scenario};
use cursor_testkit::brute::{prefix_assignment, safe_order_exists, State};

const TOPOLOGIES: [&str; 4] = ["abilene", "ring:6", "grid:3x3", "ba:12:2"];

/// Parameter variants a scenario accepts: default, `shared_prefix`, `primary_prefix` for the BGP
/// scenarios other than `acquisition` / `split`; default and five flows for the IGP ones, so that
/// the cyclic case below stays exercised.
fn variants(sc: Scenario) -> Vec<(&'static str, Params)> {
    let mut v = vec![("default", Params::default())];
    if sc.is_igp() {
        v.push((
            "five_flows",
            Params {
                flows: 5,
                ..Params::default()
            },
        ));
    }
    if !sc.is_igp() && !sc.is_two_sided() && !sc.is_rehome() {
        v.push((
            "shared_prefix",
            Params {
                shared_prefix: true,
                ..Params::default()
            },
        ));
        v.push((
            "primary_prefix",
            Params {
                primary_prefix: true,
                ..Params::default()
            },
        ));
    }
    v
}

/// What one scenario instance gave.
enum Outcome {
    /// A sequence, checked at every prefix: the number of updates, whether the stringent rules
    /// were cyclic (the exact search found the order), and whether the verdict was compared with
    /// the exhaustive search.
    Checked {
        updates: usize,
        cyclic: bool,
        verified: bool,
    },
    /// Cyclic stringent rules and no safe order (compared with the exhaustive search when
    /// `verified`).
    NoOrder { verified: bool },
}

fn check(sc: Scenario, topo_spec: &str, label: &str, params: &Params) -> Outcome {
    let topo = topology(topo_spec, 1).unwrap();
    let spec = generate(sc, &topo, params).unwrap();
    let net = Network::from_spec(&spec).unwrap();
    let what = format!("{sc} on {topo_spec} ({label})");
    let opts = Options::default();
    let an = analyze(&net, &opts).unwrap_or_else(|e| panic!("{what}: {}", e.describe(&net)));
    assert!(
        an.unsafe_instances.is_empty(),
        "{what}: unsafe at an end: {:?}",
        an.unsafe_instances
            .iter()
            .map(|u| (net.describe_property(&net.properties[u.instance]), u.corner))
            .collect::<Vec<_>>()
    );
    let nu = net.num_updates();
    let g = Graph::from_network(&net);
    // The two IGP scenarios: the stringent rules (every negative literal before every positive
    // one) are stronger than the A-B rules they stand for, and with several flows they are often
    // cyclic. The exact search on the A-B rules then decides (design.md, section 5). For small
    // instances its verdict is compared with an exhaustive search over the configurations, so
    // that neither a lost order nor an unsafe network would pass unnoticed.
    let verified = nu <= 14;
    match synthesize(&net, &opts) {
        Ok(out) => {
            for k in 0..=nu {
                let a = prefix_assignment(nu, &out.sequence, k);
                let mut st = State::new(&net, &g, &a, opts.ecmp);
                for p in &net.properties {
                    assert!(
                        !st.violated(p),
                        "{what}: {} violated after {k} updates",
                        net.describe_property(p)
                    );
                }
            }
            let cyclic = out.stats.fallback.is_some();
            assert!(!cyclic || sc.is_igp(), "{what}: cyclic stringent rules");
            let verified = cyclic && verified;
            if verified {
                assert!(safe_order_exists(&net, &g, opts.ecmp), "{what}");
            }
            Outcome::Checked {
                updates: nu,
                cyclic,
                verified,
            }
        }
        Err(Error::NoSafeOrder { .. }) if sc.is_igp() => {
            if verified {
                assert!(
                    !safe_order_exists(&net, &g, opts.ecmp),
                    "{what}: no order found although a safe order exists"
                );
            }
            Outcome::NoOrder { verified }
        }
        Err(e) => panic!("{what}: {}", e.describe(&net)),
    }
}

#[test]
fn every_scenario_is_safe_and_its_sequence_checks() {
    let (mut checked, mut updates, mut cyclic, mut ordered, mut none, mut verified) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut cyclic_default = Vec::new();
    for sc in Scenario::ALL {
        for t in TOPOLOGIES {
            for (label, params) in variants(sc) {
                let outcome = check(sc, t, label, &params);
                let is_cyclic = match outcome {
                    Outcome::Checked {
                        updates: n,
                        cyclic: c,
                        verified: v,
                    } => {
                        checked += 1;
                        updates += n;
                        ordered += usize::from(c);
                        verified += usize::from(v);
                        c
                    }
                    Outcome::NoOrder { verified: v } => {
                        none += 1;
                        verified += usize::from(v);
                        true
                    }
                };
                if is_cyclic {
                    cyclic += 1;
                    if label == "default" {
                        cyclic_default.push(format!("{sc} on {t}"));
                    }
                }
            }
        }
    }
    eprintln!(
        "scenarios: {checked} sequences checked at every prefix ({updates} updates in total); \
         {cyclic} IGP instances with cyclic stringent rules: {ordered} ordered by the exact \
         search, {none} without a safe order; {verified} verdicts compared with the exhaustive \
         search"
    );
    // With one flow, the IGP scenarios have acyclic stringent rules on these topologies too.
    assert!(
        cyclic_default.is_empty(),
        "cyclic with one flow: {cyclic_default:?}"
    );
    // Every BGP scenario instance (8 scenarios, 4 topologies, 3 or 1 variants) succeeds, and so
    // does every one-flow IGP instance (2 scenarios, 4 topologies).
    assert_eq!(checked + none, 5 * 4 * 3 + 3 * 4 + 2 * 4 * 2);
    // The five-flow instances keep the cyclic branch, the exact search and the exhaustive
    // comparison exercised.
    assert!(
        ordered > 0,
        "no cyclic instance ordered by the exact search"
    );
    assert!(
        verified > 0,
        "no cyclic instance compared with the exhaustive search"
    );
}

/// Where the primary egress `p` and the backup egress `b` of `primary_prefix` sit in a layout.
/// Each case reaches a different branch of the rule behind the waypoint sources
/// (`cursor_scenarios::primary_sources`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum PrimaryCase {
    /// Several clusters; `p` is a reflector, `b` in another cluster.
    PReflectorBElsewhere,
    /// Several clusters; `b` is a reflector, `p` in another cluster.
    BReflectorPElsewhere,
    /// Several clusters; `b` is a reflector and `p` one of its clients.
    BReflectorPClient,
    /// Several clusters; `p` and `b` in different clusters and a third cluster with neither.
    ApartWithThirdCluster,
    /// One cluster whose reflector is `b`.
    SingleClusterBReflector,
}

impl PrimaryCase {
    fn holds(self, lay: &Layout) -> bool {
        let (p, b) = (lay.primary_egress.unwrap(), lay.backup_egress.unwrap());
        let refl = |r: u32| lay.reflectors.contains(&r);
        let (cp, cb) = (lay.cluster_of[p as usize], lay.cluster_of[b as usize]);
        let multi = lay.reflectors.len() > 1;
        match self {
            PrimaryCase::PReflectorBElsewhere => multi && refl(p) && cp != cb,
            PrimaryCase::BReflectorPElsewhere => multi && refl(b) && cp != cb,
            PrimaryCase::BReflectorPClient => multi && refl(b) && cp == cb,
            PrimaryCase::ApartWithThirdCluster => {
                cp != cb && (0..lay.reflectors.len() as u32).any(|c| c != cp && c != cb)
            }
            PrimaryCase::SingleClusterBReflector => !multi && refl(b),
        }
    }
}

/// `primary_prefix` placements that the default parameters on [`TOPOLOGIES`] do not produce
/// (those cover `p` as the single reflector, `p` as a reflector with `b` as its client, and `p`
/// and `b` as clients of one cluster next to a cluster with neither). A source wrongly included
/// or left out makes an end configuration unsafe or the waypoint check of a prefix fail. The
/// seeds were found by trying seeds in order; each case is asserted to hold, so a generator
/// change that moves the egresses fails here instead of silently testing something else.
#[test]
fn primary_prefix_placements_are_safe_and_check() {
    let multi = [Scenario::Fm2Mcrr, Scenario::Mcrr2Fm, Scenario::Fm2Msrr];
    let single = [Scenario::Fm2Scrr, Scenario::Scrr2Fm];
    let cases: [(PrimaryCase, &str, Option<usize>, u64); 7] = [
        (PrimaryCase::PReflectorBElsewhere, "abilene", None, 2),
        (PrimaryCase::BReflectorPElsewhere, "abilene", None, 25),
        (PrimaryCase::BReflectorPClient, "abilene", None, 44),
        (PrimaryCase::BReflectorPClient, "grid:3x3", None, 17),
        (PrimaryCase::ApartWithThirdCluster, "abilene", Some(3), 0),
        (PrimaryCase::SingleClusterBReflector, "abilene", None, 44),
        (PrimaryCase::SingleClusterBReflector, "grid:3x3", None, 11),
    ];
    let mut checked = 0;
    for (case, t, clusters, seed) in cases {
        let scenarios: &[Scenario] = if case == PrimaryCase::SingleClusterBReflector {
            &single
        } else {
            &multi
        };
        for &sc in scenarios {
            let params = Params {
                primary_prefix: true,
                clusters,
                seed,
                ..Params::default()
            };
            let lay = layout(sc, &topology(t, 1).unwrap(), &params).unwrap();
            assert!(case.holds(&lay), "{sc} on {t} seed {seed}: not {case:?}");
            let label = format!("primary_prefix, {case:?}, seed {seed}");
            match check(sc, t, &label, &params) {
                Outcome::Checked { cyclic: false, .. } => checked += 1,
                _ => unreachable!("BGP scenarios are not cyclic"),
            }
        }
    }
    assert_eq!(checked, 5 * 3 + 2 * 2);
}

/// Identical outputs for 1 and 4 threads on BGP scenario instances.
#[test]
fn scenario_output_does_not_depend_on_thread_count() {
    for sc in Scenario::ALL {
        for (label, params) in variants(sc) {
            let topo = topology("ba:12:2", 1).unwrap();
            let net = Network::from_spec(&generate(sc, &topo, &params).unwrap()).unwrap();
            let run = |threads| {
                synthesize(
                    &net,
                    &Options {
                        threads,
                        ..Options::default()
                    },
                )
                .map(|o| (o.levels, o.sequence, o.clauses))
            };
            assert_eq!(run(1), run(4), "{sc} ({label})");
        }
    }
}

/// `primary_prefix` with skipping (the default of `synthesize`). `fm2mcrr` and `fm2scrr` change
/// no weight, so the IGP graph is static and nothing is deferred. In `fm2msrr` cross-cluster
/// weights change, so every waypoint instance whose source can select the backup egress `b` is
/// deferred, and:
///
/// - `b`'s route can only beat `p`'s where it is learned ahead of it by the class step of the
///   ranking: at `b` itself, and at the reflector of `b`'s cluster while `b` is its client and
///   `p` is not. When `b` is not in `p`'s cluster, or `p` is the reflector of that cluster (and
///   always selects its own route), no source and no router whose selection a source depends on
///   is such a place. A source then selects `b` only where `p`'s route does not arrive, and
///   `p`'s route for `primary` travels exactly like the route of `p`'s own prefix, whose
///   reachability is asked from every router: every deferred instance is covered. Selection
///   never needs a label DAG (no tier has two egress routers) and reachability needs no run
///   (no link comes or goes), so no IGP run happens at all;
/// - when `p` and `b` are clients in one cluster, its reflector selects `b` although `p`'s
///   route arrives in the states where `b`'s client session exists and `p`'s does not yet (and
///   its clients that already lost their session to `p` follow it). That is a real violation
///   in intermediate states, which reachability does not cover: those instances are computed
///   exactly in the second round, with a label DAG.
#[test]
fn primary_prefix_waypoints_are_covered() {
    let (mut apart, mut together) = (0, 0);
    for sc in [Scenario::Fm2Msrr, Scenario::Fm2Mcrr, Scenario::Fm2Scrr] {
        for t in TOPOLOGIES {
            let params = Params {
                primary_prefix: true,
                ..Params::default()
            };
            let topo = topology(t, 1).unwrap();
            let net = Network::from_spec(&generate(sc, &topo, &params).unwrap()).unwrap();
            let out = synthesize(&net, &Options::default())
                .unwrap_or_else(|e| panic!("{sc} on {t}: {}", e.describe(&net)));
            let s = out.stats;
            eprintln!(
                "{sc} on {t}: {} deferred, {} covered, {} IGP runs, {} clauses",
                s.deferred_instances, s.covered_instances, s.bgp_igp_runs, s.clauses
            );
            if sc != Scenario::Fm2Msrr {
                assert_eq!(s.deferred_instances, 0, "{sc} on {t}");
                continue;
            }
            assert!(s.deferred_instances > 0, "{sc} on {t}");
            let lay = layout(sc, &topo, &params).unwrap();
            let (p, b) = (lay.primary_egress.unwrap(), lay.backup_egress.unwrap());
            let shared = lay.cluster_of[p as usize] == lay.cluster_of[b as usize];
            if !shared || lay.reflectors.contains(&p) {
                assert_eq!(s.covered_instances, s.deferred_instances, "{sc} on {t}");
                assert_eq!(s.rerun_tasks, 0, "{sc} on {t}");
                assert_eq!(s.bgp_igp_runs, 0, "{sc} on {t}");
                assert_eq!(s.labels, 0, "{sc} on {t}");
                apart += 1;
            } else {
                assert!(s.covered_instances < s.deferred_instances, "{sc} on {t}");
                // The uncovered instances have clauses of their own: they are real.
                let lazy = cursor_core::analyze_for_synthesis(&net, &Options::default()).unwrap();
                let exact = analyze(&net, &Options::default()).unwrap();
                assert!(lazy.clauses.len() < exact.clauses.len() || s.covered_instances == 0);
                assert!(net.properties.iter().enumerate().any(|(i, p)| {
                    matches!(p.kind, cursor_model::PropertyKind::Waypoint { .. })
                        && lazy.clauses.iter().any(|(_, q)| q == i as u32)
                }));
                together += 1;
            }
        }
    }
    eprintln!(
        "fm2msrr: {apart} instances with p and b apart or p the reflector, {together} with p and b clients in one cluster"
    );
    assert!(apart > 0 && together > 0);
}

/// `fm2msrr` with `primary_prefix` and `waypoints_only`: only the waypoint instances "to
/// `primary` via `p`", which nothing else covers.
///
/// With `egress_waypoints` every instance is read by egress (`p` announces `primary`), and:
/// nothing is deferred; no IGP run happens at all (selection never compares IGP costs because
/// `p` and `b` differ in local preference, and no link comes or goes), so there is no label and
/// every clause is over session updates only; the corners are safe because `primary_sources`
/// lists only routers that select `p` in both end configurations. A sequence is found on these
/// topologies, and it is checked at each prefix under both readings.
///
/// With the default reading the corners are safe too (its violations lie inside those of the
/// egress reading); whether the stringent rules are acyclic, and what the exact search then
/// gives, is reported, not asserted, and a sequence found is checked in the same way. Both
/// readings give the same output for 1, 4 and all threads.
#[test]
fn waypoints_only_with_both_readings() {
    let params = Params {
        primary_prefix: true,
        waypoints_only: true,
        ..Params::default()
    };
    for t in TOPOLOGIES {
        let topo = topology(t, 1).unwrap();
        let spec = generate(Scenario::Fm2Msrr, &topo, &params).unwrap();
        let net = Network::from_spec(&spec).unwrap();
        let g = Graph::from_network(&net);
        let nu = net.num_updates();
        let instances = net.properties.len();
        assert!(instances > 0, "{t}");
        let p = layout(Scenario::Fm2Msrr, &topo, &params)
            .unwrap()
            .primary_egress
            .unwrap();
        let via = net.find_router(&topo.names[p as usize]).unwrap();
        assert!(net
            .properties
            .iter()
            .all(|q| q.kind == PropertyKind::Waypoint { via }));
        for egress in [true, false] {
            let what = format!("fm2msrr waypoints only on {t}, egress reading {egress}");
            let opts = Options {
                egress_waypoints: egress,
                ..Options::default()
            };
            let an = analyze(&net, &opts).unwrap();
            assert!(an.unsafe_instances.is_empty(), "{what}");
            let r = synthesize(&net, &opts);
            let strip = |r: &Result<cursor_core::Output, Error>| {
                r.clone().map(|o| (o.levels, o.sequence, o.clauses))
            };
            for threads in [1, 4] {
                let other = synthesize(&net, &Options { threads, ..opts });
                assert_eq!(strip(&r), strip(&other), "{what}, {threads} threads");
            }
            if egress {
                let out = r
                    .as_ref()
                    .unwrap_or_else(|e| panic!("{what}: {}", e.describe(&net)));
                let s = out.stats;
                assert_eq!(s.egress_waypoint_instances, instances, "{what}");
                assert_eq!(s.deferred_instances, 0, "{what}");
                assert_eq!((s.bgp_igp_runs, s.labels), (0, 0), "{what}");
                for (c, _) in out.clauses.iter() {
                    for l in c {
                        let name = net.update_name(l.update());
                        assert!(
                            name.starts_with("rr-") || name.starts_with("rm-"),
                            "{what}: {name}"
                        );
                    }
                }
            }
            match &r {
                Ok(out) => {
                    for k in 0..=nu {
                        let a = prefix_assignment(nu, &out.sequence, k);
                        let mut st = State::new(&net, &g, &a, opts.ecmp);
                        for q in &net.properties {
                            let Target::Prefix(x) = q.dst else { panic!() };
                            let chosen = st.selection(x)[2 * q.src as usize + 1];
                            let by_egress =
                                chosen.is_some_and(|f| net.externals[f as usize].router != via);
                            assert!(
                                !by_egress,
                                "{what}: {} (egress reading)",
                                net.describe_property(q)
                            );
                            assert!(!st.violated(q), "{what}: {}", net.describe_property(q));
                        }
                    }
                    eprintln!(
                        "{what}: {nu} updates, {} rules, {} levels{}; {} deferred, {} IGP runs",
                        out.clauses.len(),
                        out.levels.len(),
                        if out.stats.fallback.is_some() {
                            " (cyclic stringent rules, ordered by the exact search)"
                        } else {
                            ""
                        },
                        out.stats.deferred_instances,
                        out.stats.bgp_igp_runs
                    );
                }
                Err(Error::NoSafeOrder { .. }) => {
                    eprintln!("{what}: cyclic stringent rules, no safe order");
                }
                Err(e) => panic!("{what}: {}", e.describe(&net)),
            }
        }
    }
}
