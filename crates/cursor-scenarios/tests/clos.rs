//! `clos-refresh`: shape parsing, parameter validation, counts, names, determinism, and the
//! initial and target fabrics (built by applying the deltas; no routing is computed).

mod common;

use std::collections::{BTreeMap, BTreeSet};

use cursor_model::spec::PropertySpec;
use cursor_model::Network;
use cursor_scenarios::clos::{fabric_name, new_fabric_name, new_spine_name, spine_name, tor_name};
use cursor_scenarios::{generate_clos, ClosLayout, ClosParams, ClosShape, GenError};

fn shape(spec: &str) -> ClosShape {
    ClosShape::parse(spec).unwrap_or_else(|e| panic!("{spec}: {e}"))
}

/// Router name -> set of neighbours, from `(a, b, ..)` link tuples.
fn neighbours(cfg: &common::Config) -> BTreeMap<String, BTreeSet<String>> {
    let mut adj: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (a, b, wab, wba) in &cfg.links {
        assert_eq!((*wab, *wba), (1, 1), "every link has weight 1");
        adj.entry(a.clone()).or_default().insert(b.clone());
        adj.entry(b.clone()).or_default().insert(a.clone());
    }
    adj
}

#[test]
fn shapes_parse_and_reject() {
    assert_eq!(shape("clos:16"), ClosShape::with_pods(16));
    assert_eq!(
        shape("clos:6:3:5:2"),
        ClosShape {
            pods: 6,
            planes: 3,
            spines: 5,
            tors: 2
        }
    );
    assert_eq!(shape("clos:6:3:5:2").to_string(), "clos:6:3:5:2");
    for bad in [
        "clos",
        "clos:",
        "clos:x",
        "clos:1",
        "clos:4:1:4:4",
        "clos:4:4:1:4",
        "clos:4:4:4:0",
        "clos:4:4:4",
        "clos:4:4:4:4:4",
        "ba:10:2",
    ] {
        assert!(
            matches!(ClosShape::parse(bad), Err(GenError::TopologySpec { .. })),
            "{bad} should be rejected"
        );
    }
}

#[test]
fn defaults() {
    let p = ClosParams::new(shape("clos:8"));
    assert_eq!(p.spine_planes, 2);
    assert_eq!(p.spine_swaps, 1);
    assert_eq!(p.fabric_every, 4);
    assert_eq!(p.min_paths, 14);
    assert!(!p.free_ports);
    // ceil(spines / 2) of slack: 5 spines per plane, 3 planes -> 15 - 3.
    assert_eq!(ClosParams::new(shape("clos:8:3:5:2")).min_paths, 12);
    let lay = ClosLayout::new(&p);
    assert_eq!(lay.fabric_swaps, vec![(0, 2), (4, 3)]);
    assert_eq!(lay.fabric_swap_plane(4), Some(3));
    assert_eq!(lay.fabric_swap_plane(1), None);
    assert_eq!(lay.spine_swaps(), 2);
}

#[test]
fn invalid_parameters_are_rejected() {
    let base = ClosParams::new(shape("clos:8"));
    let cases = [
        ClosParams {
            spine_planes: 5,
            ..base.clone()
        },
        ClosParams {
            spine_swaps: 4,
            ..base.clone()
        },
        // Fabric swaps need a plane without spine replacements.
        ClosParams {
            spine_planes: 4,
            ..base.clone()
        },
        ClosParams {
            min_paths: 0,
            ..base.clone()
        },
        ClosParams {
            min_paths: 17,
            ..base.clone()
        },
        // Nothing replaced.
        ClosParams {
            spine_swaps: 0,
            fabric_every: 0,
            ..base.clone()
        },
    ];
    for p in cases {
        assert!(
            matches!(generate_clos(&p), Err(GenError::InvalidParam { .. })),
            "{p:?} should be rejected"
        );
    }
    // Spine replacements in every plane are fine without fabric swaps.
    let all_planes = ClosParams {
        spine_planes: 4,
        fabric_every: 0,
        ..base
    };
    assert!(generate_clos(&all_planes).is_ok());
}

#[test]
fn counts_names_and_end_fabrics() {
    for (spec, spine_swaps, fabric_every, free_ports) in [
        ("clos:8", 1, 4, false),
        ("clos:8", 2, 4, false),
        ("clos:9", 1, 2, false),
        ("clos:5:3:5:2", 2, 1, false),
        ("clos:6", 1, 4, true),
        ("clos:4", 0, 1, false),
    ] {
        let s = shape(spec);
        let p = ClosParams {
            spine_swaps,
            fabric_every,
            free_ports,
            ..ClosParams::new(s)
        };
        let what = format!("{spec} spine_swaps={spine_swaps} fabric_every={fabric_every}");
        let spec_ = generate_clos(&p).unwrap();
        let lay = ClosLayout::new(&p);
        let swaps = lay.fabric_swaps.len();
        assert_eq!(swaps, s.pods.div_ceil(fabric_every), "{what}");
        let spines_replaced = (s.planes / 2) * spine_swaps;

        // Routers, links, updates, properties.
        let routers = s.pods * (s.tors + s.planes) + s.planes * s.spines;
        assert_eq!(
            spec_.routers.len(),
            routers + swaps + spines_replaced,
            "{what}"
        );
        assert_eq!(
            spec_.links.len(),
            s.pods * s.planes * (s.tors + s.spines),
            "{what}"
        );
        let moves = spines_replaced * s.pods + swaps * (s.spines + s.tors);
        let per_move = if free_ports { 2 } else { 1 };
        assert_eq!(spec_.updates.len(), per_move * moves, "{what}");
        let tors = s.pods * s.tors;
        assert_eq!(spec_.properties.len(), tors * (tors - 1) / 2, "{what}");
        for prop in &spec_.properties {
            let PropertySpec::Multipath(m) = prop else {
                panic!("{what}: only multipath properties")
            };
            let dst = m.dst.as_deref().expect("router destinations");
            assert!(m.prefix.is_none(), "{what}");
            let pod = |name: &str| name[1..].split('.').next().unwrap().to_string();
            let want = if pod(&m.src) == pod(dst) {
                s.planes - 1
            } else {
                p.min_paths
            };
            assert_eq!(m.min_paths as usize, want, "{what}: {prop:?}");
        }
        let ids: BTreeSet<&str> = spec_.updates.iter().map(|u| u.id.as_str()).collect();
        assert_eq!(
            ids.len(),
            spec_.updates.len(),
            "{what}: update names unique"
        );
        if !free_ports {
            assert!(
                ids.iter().all(|id| id.starts_with("up-")
                    || id.starts_with("dn-")
                    || id.starts_with("tor-")),
                "{what}"
            );
        }

        // The instance is a valid model.
        Network::from_spec(&spec_).unwrap_or_else(|e| panic!("{what}: {e}"));

        // Initial fabric: the full Clos, new switches without links.
        let init = neighbours(&common::initial(&spec_));
        let fin = neighbours(&common::target(&spec_));
        let deg =
            |adj: &BTreeMap<String, BTreeSet<String>>, r: &str| adj.get(r).map_or(0, |n| n.len());
        for q in 0..s.pods {
            for i in 0..s.tors {
                assert_eq!(deg(&init, &tor_name(q, i)), s.planes, "{what}");
                assert_eq!(deg(&fin, &tor_name(q, i)), s.planes, "{what}");
            }
            for pl in 0..s.planes {
                let f = fabric_name(q, pl);
                assert_eq!(deg(&init, &f), s.tors + s.spines, "{what}: {f}");
                let swapped = lay.fabric_swap_plane(q) == Some(pl);
                let want = if swapped { 0 } else { s.tors + s.spines };
                assert_eq!(deg(&fin, &f), want, "{what}: {f} in the target");
                if swapped {
                    let nf = new_fabric_name(q, pl);
                    assert_eq!(deg(&init, &nf), 0, "{what}: {nf}");
                    assert_eq!(fin[&nf], init[&f], "{what}: {nf} takes over {f}'s cables");
                }
            }
        }
        for pl in 0..s.planes {
            for j in 0..s.spines {
                let sp = spine_name(pl, j);
                assert_eq!(deg(&init, &sp), s.pods, "{what}: {sp}");
                let replaced = pl < s.planes / 2 && j < spine_swaps;
                let want = if replaced { 0 } else { s.pods };
                assert_eq!(deg(&fin, &sp), want, "{what}: {sp} in the target");
                if replaced {
                    let ns = new_spine_name(pl, j);
                    assert_eq!(deg(&init, &ns), 0, "{what}: {ns}");
                    assert_eq!(fin[&ns], init[&sp], "{what}: {ns} takes over {sp}'s cables");
                }
            }
        }
    }
}

#[test]
fn generation_is_deterministic() {
    let p = ClosParams::new(shape("clos:12"));
    assert_eq!(
        generate_clos(&p).unwrap().to_json(),
        generate_clos(&p).unwrap().to_json()
    );
}
