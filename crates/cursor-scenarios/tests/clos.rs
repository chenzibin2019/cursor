//! `clos-refresh`: shape parsing, parameter validation, counts, names, AS numbers, determinism,
//! and the initial and target fabrics (built by applying the deltas; no routing is computed).

mod common;

use std::collections::{BTreeMap, BTreeSet};

use cursor_model::spec::{Delta, ExternalSpec, PropertySpec};
use cursor_model::Network;
use cursor_scenarios::clos::{
    fabric_asn, fabric_name, new_fabric_name, new_spine_name, rack_prefix, spine_name, tor_asn,
    tor_name, SPINE_ASN,
};
use cursor_scenarios::{generate_clos, ClosLayout, ClosParams, ClosShape, GenError};

fn shape(spec: &str) -> ClosShape {
    ClosShape::parse(spec).unwrap_or_else(|e| panic!("{spec}: {e}"))
}

/// Router name -> set of eBGP neighbours. There is no other routing protocol.
fn neighbours(cfg: &common::Config) -> BTreeMap<String, BTreeSet<String>> {
    assert!(cfg.links.is_empty(), "no IGP");
    assert!(cfg.sessions.is_empty(), "no iBGP");
    let mut adj: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (a, b) in &cfg.ebgp {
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
        // More pods or ToRs than the AS numbers are for.
        "clos:74968",
        "clos:4:4:4:1001",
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

        // Routers, sessions, updates, properties.
        let routers = s.pods * (s.tors + s.planes) + s.planes * s.spines;
        assert_eq!(
            spec_.routers.len(),
            routers + swaps + spines_replaced,
            "{what}"
        );
        assert_eq!(
            spec_.ebgp.len(),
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
            assert!(m.dst.is_none(), "{what}");
            let rack = m.prefix.as_deref().expect("prefix destinations");
            let pod = |name: &str| {
                let digits = name.trim_start_matches(|c: char| c.is_ascii_alphabetic());
                digits.split('.').next().unwrap().to_string()
            };
            let want = if pod(&m.src) == pod(rack) {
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

        // Initial fabric: the full Clos, new switches without sessions.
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

/// The numbering of RFC 7938, section 5.2.1: one AS for the spines, one per pod for its fabric
/// switches, one per ToR. A new switch is in the AS of the one it replaces.
#[test]
fn as_numbers_and_announcements() {
    for (spec, spine_swaps, fabric_every, free_ports) in [
        ("clos:8", 1, 4, false),
        ("clos:13:3:5:2", 2, 1, false),
        ("clos:6", 1, 4, true),
    ] {
        let s = shape(spec);
        let p = ClosParams {
            spine_swaps,
            fabric_every,
            free_ports,
            ..ClosParams::new(s)
        };
        let lay = ClosLayout::new(&p);
        let spec_ = generate_clos(&p).unwrap();
        let asn: BTreeMap<&str, u32> = spec_
            .asns
            .iter()
            .map(|a| (a.router.as_str(), a.asn))
            .collect();
        assert_eq!(asn.len(), spec_.asns.len(), "{spec}: one number per router");

        let mut want: BTreeMap<String, u32> = BTreeMap::new();
        let mut racks = Vec::new();
        for q in 0..s.pods {
            for i in 0..s.tors {
                want.insert(tor_name(q, i), tor_asn(q, i));
                racks.push(ExternalSpec::new(tor_name(q, i), rack_prefix(q, i)));
            }
            for pl in 0..s.planes {
                want.insert(fabric_name(q, pl), fabric_asn(q));
            }
        }
        for &(q, pl) in &lay.fabric_swaps {
            want.insert(new_fabric_name(q, pl), fabric_asn(q));
        }
        for pl in 0..s.planes {
            for j in 0..s.spines {
                want.insert(spine_name(pl, j), SPINE_ASN);
            }
        }
        for pl in 0..lay.spine_planes {
            for j in 0..spine_swaps {
                want.insert(new_spine_name(pl, j), SPINE_ASN);
            }
        }
        let have: BTreeMap<String, u32> = asn.iter().map(|(r, &a)| (r.to_string(), a)).collect();
        assert_eq!(have, want, "{spec}");
        let ases: BTreeSet<u32> = asn.values().copied().collect();
        assert_eq!(ases.len(), 1 + s.pods + s.pods * s.tors, "{spec}");

        // Only the ToRs originate something: the prefix of their rack.
        assert_eq!(spec_.external, racks, "{spec}");

        // The port that a cable move keeps sees the same AS before and after.
        for u in &spec_.updates {
            let mut ends = Vec::new();
            for d in &u.deltas {
                let (Delta::AddEbgp(p) | Delta::RemoveEbgp(p)) = d else {
                    panic!("{spec}: {} changes something else than a session", u.id);
                };
                ends.push((p.a.as_str(), asn[p.b.as_str()]));
            }
            ends.dedup();
            assert_eq!(ends.len(), 1, "{spec}: {}", u.id);
        }
    }

    // The numbers of the largest fabric stay apart and in the private range of RFC 6996.
    assert_eq!((fabric_asn(12), tor_asn(12, 3)), (4210000012, 4220012003));
    let (pod, tor) = (ClosShape::MAX_PODS - 1, ClosShape::MAX_TORS - 1);
    assert!((4_200_000_000..fabric_asn(0)).contains(&SPINE_ASN));
    assert!(fabric_asn(pod) < tor_asn(0, 0));
    assert_eq!(tor_asn(0, tor) + 1, tor_asn(1, 0));
    assert!(tor_asn(pod, tor) <= 4_294_967_294);
    assert!(ClosShape::parse(&format!("clos:{}:2:2:{}", pod + 1, tor + 1)).is_ok());
}

#[test]
fn generation_is_deterministic() {
    let p = ClosParams::new(shape("clos:12"));
    assert_eq!(
        generate_clos(&p).unwrap().to_json(),
        generate_clos(&p).unwrap().to_json()
    );
}
