//! `clos-refresh` end to end. On tiny fabrics the verdict of `synthesize` (an order, or none) is
//! compared with the exhaustive search over all configurations; on larger ones the returned
//! order is walked concretely at every prefix (plain Dijkstra, ECMP path counts). The order in
//! which the generator lists the updates is checked to be unsafe, so the scenario is not one in
//! which any order works. Test code only (design.md, ground rule 1).

use cursor_core::igp::Graph;
use cursor_core::{synthesize, Error, Options};
use cursor_model::Network;
use cursor_scenarios::{generate_clos, ClosParams, ClosShape};
use cursor_testkit::brute::{prefix_assignment, safe_order_exists, State};

fn params(spec: &str) -> ClosParams {
    ClosParams::new(ClosShape::parse(spec).unwrap())
}

fn network(p: &ClosParams) -> Network {
    Network::from_spec(&generate_clos(p).unwrap()).unwrap()
}

/// The first prefix of `seq` (number of updates applied) at which some instance is violated.
fn first_violation(net: &Network, seq: &[u32]) -> Option<usize> {
    let g = Graph::from_network(net);
    let nu = net.num_updates();
    (0..=nu).find(|&k| {
        let a = prefix_assignment(nu, seq, k);
        let mut st = State::new(net, &g, &a, true);
        net.properties.iter().any(|p| st.violated(p))
    })
}

/// Synthesizes; on an order, walks it and returns `Some(cyclic)`; on "no safe order", `None`.
fn synthesize_and_walk(net: &Network, what: &str) -> Option<bool> {
    match synthesize(net, &Options::default()) {
        Ok(out) => {
            assert_eq!(
                first_violation(net, &out.sequence),
                None,
                "{what}: the returned order is unsafe"
            );
            Some(out.stats.fallback.is_some())
        }
        Err(Error::NoSafeOrder { .. }) => None,
        Err(e) => panic!("{what}: {}", e.describe(net)),
    }
}

#[test]
fn tiny_fabrics_agree_with_the_exhaustive_search() {
    let (mut ordered, mut none) = (0, 0);
    for spec in [
        "clos:2:2:2:1",
        "clos:3:2:2:2",
        "clos:3:2:3:1",
        "clos:3:3:2:2",
        "clos:4:2:2:2",
    ] {
        for (fabric_every, slack_delta) in [(4, 0), (2, 0), (4, 1), (4, -1), (2, -1)] {
            let base = params(spec);
            let p = ClosParams {
                fabric_every,
                min_paths: (base.min_paths as i64 + slack_delta) as usize,
                ..base
            };
            let net = network(&p);
            let what = format!(
                "{spec} fabric_every={fabric_every} min_paths={}",
                p.min_paths
            );
            assert!(
                net.num_updates() <= 16,
                "{what}: too large for the exhaustive search"
            );
            let g = Graph::from_network(&net);
            let exists = safe_order_exists(&net, &g, true);
            match synthesize_and_walk(&net, &what) {
                Some(_) => {
                    assert!(exists, "{what}");
                    ordered += 1;
                }
                None => {
                    assert!(!exists, "{what}: no order found although one exists");
                    none += 1;
                }
            }
        }
    }
    // Both verdicts occur: one path more than the default leaves no room for the fabric swap.
    assert!(
        ordered >= 10 && none >= 3,
        "{ordered} ordered, {none} without order"
    );
}

#[test]
fn orders_check_concretely_and_need_the_exact_search() {
    for (spec, spine_swaps, fabric_every) in [
        ("clos:4", 1, 4),
        ("clos:8", 1, 4),
        ("clos:8", 2, 4),
        ("clos:6", 1, 2),
        ("clos:6:3:5:2", 2, 3),
    ] {
        let p = ClosParams {
            spine_swaps,
            fabric_every,
            ..params(spec)
        };
        let net = network(&p);
        let what = format!("{spec} spine_swaps={spine_swaps} fabric_every={fabric_every}");
        let cyclic = synthesize_and_walk(&net, &what)
            .unwrap_or_else(|| panic!("{what}: an order exists by construction"));
        // A fabric switch swap is a threshold on "moved" and "not moved" cables at once, so its
        // stringent rules are cyclic and the level-based synthesis alone cannot order it.
        assert!(cyclic, "{what}: expected cyclic stringent rules");
    }
}

#[test]
fn the_listed_order_is_unsafe() {
    // Updates are listed by kind: spine uplinks, then per swapped fabric switch all spine-side
    // cables before the ToR cables, which leaves the ToRs on the old fabric switch without
    // uplinks in that plane.
    let net = network(&params("clos:4"));
    let listed: Vec<u32> = (0..net.num_updates() as u32).collect();
    assert!(first_violation(&net, &listed).is_some());
}
