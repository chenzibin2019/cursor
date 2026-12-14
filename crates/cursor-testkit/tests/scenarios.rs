//! The nine scenarios of `cursor-scenarios` on small topologies: no end configuration is
//! unsafe, `synthesize` succeeds, and the returned sequence passes a concrete check (plain
//! Dijkstra and plain BiNode) at each of its `n + 1` prefixes. This walks the sequence only,
//! linear in `n`; it is test code (design.md, ground rule 1).
//!
//! Exception: `double-igp` and `halve-igp` give cyclic stringent rules on these topologies
//! although a safe order exists (see `check`).

use cursor_core::igp::Graph;
use cursor_core::{analyze, synthesize, Error, Options};
use cursor_model::Network;
use cursor_scenarios::{generate, topology, Params, Scenario};
use cursor_testkit::brute::{assignment, prefix_assignment, State};

const TOPOLOGIES: [&str; 4] = ["abilene", "ring:6", "grid:3x3", "ba:12:2"];

/// Parameter variants a scenario accepts: default, `shared_prefix`, `primary_prefix`.
fn variants(sc: Scenario) -> Vec<(&'static str, Params)> {
    let mut v = vec![("default", Params::default())];
    if !sc.is_igp() && !sc.is_two_sided() {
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
    /// A sequence, checked at every prefix; the number of updates.
    Checked(usize),
    /// Cyclic stringent rules although a safe order exists (verified exhaustively when
    /// `verified`).
    CyclicButOrderable { verified: bool },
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
            Outcome::Checked(nu)
        }
        // The two IGP scenarios: the stringent rules (every negative literal before every
        // positive one) are stronger than the A-B rules they stand for, and on these instances
        // they are cyclic. The paper's method has no fallback for that (design.md, section 5).
        // A safe order does exist; for small instances that is checked here exhaustively, so
        // that a cycle caused by an unsafe network would not pass unnoticed.
        Err(Error::NoStringentOrder { .. }) if sc.is_igp() => {
            let verified = nu <= 14;
            if verified {
                assert!(
                    safe_order_exists(&net, &g, opts.ecmp),
                    "{what}: cyclic rules and no safe order at all"
                );
            }
            Outcome::CyclicButOrderable { verified }
        }
        Err(e) => panic!("{what}: {}", e.describe(&net)),
    }
}

/// Exhaustive search (test code, tiny instances only): is there an order in which every
/// configuration on the way is safe? Dynamic programming over the subsets of applied updates.
fn safe_order_exists(net: &Network, g: &Graph, ecmp: bool) -> bool {
    let n = net.num_updates();
    let full = 1usize << n;
    let mut ok = vec![false; full];
    for m in 0..full {
        let a = assignment(n, m as u64);
        let mut st = State::new(net, g, &a, ecmp);
        if net.properties.iter().any(|p| st.violated(p)) {
            continue;
        }
        ok[m] = m == 0 || (0..n).any(|u| m >> u & 1 == 1 && ok[m & !(1 << u)]);
    }
    ok[full - 1]
}

#[test]
fn every_scenario_is_safe_and_its_sequence_checks() {
    let (mut checked, mut updates, mut cyclic, mut verified) = (0usize, 0usize, 0usize, 0usize);
    for sc in Scenario::ALL {
        for t in TOPOLOGIES {
            for (label, params) in variants(sc) {
                match check(sc, t, label, &params) {
                    Outcome::Checked(n) => {
                        checked += 1;
                        updates += n;
                    }
                    Outcome::CyclicButOrderable { verified: v } => {
                        cyclic += 1;
                        verified += usize::from(v);
                    }
                }
            }
        }
    }
    eprintln!(
        "scenarios: {checked} sequences checked at every prefix ({updates} updates in total); {cyclic} IGP instances with cyclic stringent rules, {verified} of them shown orderable by exhaustive search"
    );
    // Every BGP scenario instance (7 scenarios, 4 topologies, 3 or 1 variants) succeeds.
    assert_eq!(checked, 5 * 4 * 3 + 2 * 4);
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
