//! `clos-refresh` end to end. On tiny fabrics the verdict of `synthesize` (an order, or none) is
//! compared with the exhaustive search over all configurations; on larger ones the returned
//! order is walked concretely, playing out eBGP and counting ECMP paths after every update. The
//! order in which the generator lists the updates is checked to be unsafe, so the scenario is not
//! one in which any order works. The rules are also compared with those of the IGP executor on
//! the same cables. Test code only (design.md, ground rule 1).

use std::collections::BTreeMap;

use cursor_bdd::{Bdd, Manager};
use cursor_core::igp::Graph;
use cursor_core::{analyze, synthesize, Analysis, Error, Options};
use cursor_model::spec::{Delta, Dst, LinkSpec, PropertySpec, RouterPair, UpdateSpec};
use cursor_model::{Network, Spec};
use cursor_scenarios::{generate_clos, ClosParams, ClosShape};
use cursor_testkit::brute::{assignment, prefix_assignment, safe_order_exists, State};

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

/// The fabric with an IGP in the place of eBGP: a link of weight 1 for every session, and a rack's
/// prefix replaced by the ToR that originates it.
fn igp_twin(spec: &Spec) -> Spec {
    let link = |p: &RouterPair| LinkSpec::new(p.a.clone(), p.b.clone(), 1);
    let tor: BTreeMap<&str, &str> = spec
        .external
        .iter()
        .map(|e| (e.prefix.as_str(), e.router.as_str()))
        .collect();
    let mut twin = Spec::new(spec.routers.iter().cloned());
    twin.links = spec.ebgp.iter().map(link).collect();
    twin.updates = spec
        .updates
        .iter()
        .map(|u| {
            let deltas = u.deltas.iter().map(|d| match d {
                Delta::AddEbgp(p) => Delta::AddLink(link(p)),
                Delta::RemoveEbgp(p) => Delta::remove_link(p.a.clone(), p.b.clone()),
                other => panic!("{other:?}"),
            });
            UpdateSpec::new(u.id.clone(), deltas.collect())
        })
        .collect();
    twin.properties = spec
        .properties
        .iter()
        .map(|p| {
            let PropertySpec::Multipath(m) = p else {
                panic!("{p:?}")
            };
            let rack = m.prefix.as_deref().expect("a prefix destination");
            PropertySpec::multipath(m.src.clone(), Dst::router(tor[rack]), m.min_paths)
        })
        .collect();
    twin
}

/// Per property instance, the states in which one of its clauses is true. Update `u` is variable
/// `u` of `m`.
fn violations(m: &mut Manager, net: &Network, an: &Analysis) -> Vec<Bdd> {
    let mut out = vec![Bdd::FALSE; net.properties.len()];
    for (lits, instance) in an.clauses.iter() {
        let mut cube = Bdd::TRUE;
        for l in lits {
            let x = m.lit(l.update(), l.is_positive());
            cube = m.and(cube, x);
        }
        let f = &mut out[instance as usize];
        *f = m.or(*f, cube);
    }
    out
}

/// The AS numbers leave exactly the paths that go up once and down once, and every state of the
/// refresh has one between any two racks (each plane keeps an old spine, and in the planes with
/// new spines no fabric switch is replaced). An IGP with equal link weights uses the same paths,
/// so its executor, which shares only the label DAG with the one for eBGP, has to find the same
/// violations.
#[test]
fn the_same_violations_as_with_an_igp() {
    let mut clauses = 0;
    for (spec, spine_swaps, fabric_every, slack_delta, free_ports) in [
        ("clos:2:2:2:1", 1, 1, 0, false),
        ("clos:8", 1, 4, 0, false),
        ("clos:8", 1, 4, 1, false),
        ("clos:6", 2, 2, -2, false),
        ("clos:5:3:5:2", 3, 1, -3, false),
        ("clos:4:3:3:2", 1, 2, 0, true),
    ] {
        let base = params(spec);
        let p = ClosParams {
            spine_swaps,
            fabric_every,
            min_paths: (base.min_paths as i64 + slack_delta) as usize,
            free_ports,
            ..base
        };
        let what = format!("{p:?}");
        let spec = generate_clos(&p).unwrap();
        let ebgp = Network::from_spec(&spec).unwrap();
        let igp = Network::from_spec(&igp_twin(&spec)).unwrap();
        let [e, i] = [&ebgp, &igp].map(|net| analyze(net, &Options::default()).unwrap());
        assert_eq!(e.unsafe_instances, i.unsafe_instances, "{what}");
        assert_eq!((e.stats.labels, i.stats.ebgp_labels), (0, 0), "{what}");
        let mut m = Manager::new();
        for _ in 0..ebgp.num_updates() {
            m.new_var();
        }
        let (fe, fi) = (violations(&mut m, &ebgp, &e), violations(&mut m, &igp, &i));
        for (x, prop) in ebgp.properties.iter().enumerate() {
            let prop = ebgp.describe_property(prop);
            assert_eq!(fe[x], fi[x], "{what}: {prop}");
        }
        clauses += e.clauses.len();
    }
    assert!(clauses > 10_000, "{clauses}");
}

/// With two planes, both with new fabric switches, two pods can lose every way up and down between
/// them for a while: one pod has none through the first plane, the other none through the second.
/// An IGP then goes through a third pod, down to one of its racks and up again. The fabric switches
/// of that pod drop such a route, which has passed their AS, and the racks are cut off. So an order
/// that is safe with the IGP can be unsafe with eBGP.
#[test]
fn no_way_through_a_third_pod() {
    let p = ClosParams {
        spine_planes: 0,
        fabric_every: 1,
        min_paths: 1,
        ..params("clos:3:2:2:2")
    };
    let spec = generate_clos(&p).unwrap();
    let net = Network::from_spec(&spec).unwrap();
    let nu = net.num_updates();
    let [ebgp, igp] = [spec.clone(), igp_twin(&spec)].map(|spec| {
        let net = Network::from_spec(&spec).unwrap();
        let g = Graph::from_network(&net);
        let safe = |state: usize| {
            let mut st = State::new(&net, &g, &assignment(nu, state as u64), true);
            !net.properties.iter().any(|p| st.violated(p))
        };
        (0..1usize << nu).map(safe).collect::<Vec<bool>>()
    });
    assert!(ebgp.iter().zip(&igp).all(|(&e, &i)| i || !e));

    // The states on the orders that are safe with the IGP: reached from the initial one and
    // leading to the target one.
    let last = (1usize << nu) - 1;
    let mut reached = igp.clone();
    for state in 1..=last {
        let before = |u: usize| state >> u & 1 == 1 && reached[state & !(1 << u)];
        reached[state] = reached[state] && (0..nu).any(before);
    }
    let mut leading = igp.clone();
    for state in (0..last).rev() {
        let after = |u: usize| state >> u & 1 == 0 && leading[state | 1 << u];
        leading[state] = leading[state] && (0..nu).any(after);
    }
    let cut_off = (0..=last).filter(|&s| reached[s] && leading[s] && !ebgp[s]);
    assert!(cut_off.count() > 0);

    assert!(synthesize_and_walk(&net, "eBGP").is_some());
}
