//! Topologies, GML parsing and error reporting.

use cursor_model::Network;
use cursor_scenarios::{
    generate, layout, parse_gml, topology, GenError, Params, Scenario, Topology,
};

fn connected(t: &Topology) -> bool {
    let n = t.names.len();
    let mut seen = vec![false; n];
    seen[0] = true;
    let mut stack = vec![0u32];
    while let Some(v) = stack.pop() {
        for &(a, b) in &t.edges {
            let w = if a == v {
                b
            } else if b == v {
                a
            } else {
                continue;
            };
            if !seen[w as usize] {
                seen[w as usize] = true;
                stack.push(w);
            }
        }
    }
    seen.iter().all(|&s| s)
}

#[test]
fn barabasi_albert_edge_count_and_connectivity() {
    for (n, m) in [
        (3, 1),
        (3, 2),
        (10, 1),
        (30, 2),
        (120, 3),
        (450, 3),
        (60, 7),
    ] {
        for seed in 0..3 {
            let t = topology(&format!("ba:{n}:{m}"), seed).unwrap();
            assert_eq!(t.names.len(), n);
            assert_eq!(
                t.edges.len(),
                m * (m + 1) / 2 + (n - m - 1) * m,
                "ba:{n}:{m}"
            );
            assert!(connected(&t));
            assert!(t.validate().is_ok());
            // Every router after the clique has exactly m earlier neighbours.
            for v in m + 1..n {
                let earlier = t
                    .edges
                    .iter()
                    .filter(|&&(a, b)| b as usize == v && (a as usize) < v);
                assert_eq!(earlier.count(), m);
            }
        }
    }
}

#[test]
fn fixed_topologies() {
    let a = topology("abilene", 0).unwrap();
    assert_eq!((a.names.len(), a.edges.len()), (11, 14));
    let r = topology("ring:8", 0).unwrap();
    assert_eq!(r.edges.len(), 8);
    assert!(r.edges.contains(&(0, 7)));
    let g = topology("grid:4x3", 0).unwrap();
    assert_eq!((g.names.len(), g.edges.len()), (12, 3 * 3 + 4 * 2));
    assert_eq!(topology("grid:3x1", 0).unwrap().edges, vec![(0, 1), (1, 2)]);
    for t in [&a, &r, &g] {
        assert!(connected(t));
        assert!(t.edges.windows(2).all(|w| w[0] < w[1]));
    }
    assert_eq!(r.names[3], "r3");
}

const SAMPLE: &str = r#"
# A comment line.
Creator "Topology Zoo Toolset"
Version "1.0"
graph [
  directed 0
  multigraph 1
  label "Sample Net"
  GeoLocation "Somewhere, Earth"
  node [ id 0 label "New York" Country "United States" Longitude -74.0 Latitude 40.7
    graphics [ x 1.5 y -2 type "oval" ] ]
  node [
    id 1
    label "Boston"
  ]
  node [ id 2 label "Boston" ] node [ id 3 ]
  node [ id 4 label "Lone Island" ]
  node [ id 5 label "X" ] node [ id 6 label "Y" ]
  node [ id 7 label "  Chicago-West  " ]
  node [ id 8 label "n2" ]
  edge [ source 0 target 1 LinkLabel "10 Gbps" LinkSpeedRaw 10000000000.0 ]
  edge [ source 1 target 0 LinkLabel "parallel" ]
  edge [ source 1 target 2 ]
  edge [ source 2 target 3 ]
  edge [ source 3 target 3 ]
  edge [ source 7 target 3 ]
  edge [ source 8 target 7 ]
  edge [ source 5 target 6 ]
]
"#;

#[test]
fn gml_sample() {
    let t = parse_gml(SAMPLE).unwrap();
    // Kept: 0, 1, 2, 3, 7, 8. Dropped: isolated 4 and the smaller component {5, 6}.
    assert_eq!(
        t.names,
        ["New_York", "n1", "n2", "n3", "Chicago_West", "n8"],
        "duplicate labels, a missing label and a label shaped like a fallback name get n<id>"
    );
    assert_eq!(t.edges, vec![(0, 1), (1, 2), (2, 3), (3, 4), (4, 5)]);
    assert!(t.validate().is_ok());

    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("cursor-scenarios-gml");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sample.gml");
    std::fs::write(&path, SAMPLE).unwrap();
    let from_file = topology(&format!("gml:{}", path.display()), 0).unwrap();
    assert_eq!(from_file, t);
    for sc in Scenario::ALL {
        let spec = generate(sc, &t, &Params::default()).unwrap();
        Network::from_spec(&spec).unwrap_or_else(|e| panic!("{sc}: {e}"));
    }
}

#[test]
fn gml_ties_keep_the_component_with_the_smallest_id() {
    let text = "graph [ node [ id 9 ] node [ id 3 ] node [ id 4 ] node [ id 1 ] node [ id 2 ] \
                node [ id 0 ] edge [ source 9 target 4 ] edge [ source 4 target 3 ] \
                edge [ source 0 target 1 ] edge [ source 1 target 2 ] ]";
    let t = parse_gml(text).unwrap();
    assert_eq!(t.names, ["n0", "n1", "n2"]);
}

#[test]
fn gml_structural_errors() {
    let cases = [
        ("graph [ node [ id 0 ]", "not closed"),
        ("graph [ node [ id 0 ] ] ]", "without a matching"),
        ("graph [ label \"open ]", "unterminated"),
        ("Creator \"x\"", "no graph"),
        ("graph [ node [ label \"a\" ] ]", "no integer id"),
        (
            "graph [ node [ id 1 ] node [ id 1 ] ]",
            "two nodes with id 1",
        ),
        (
            "graph [ node [ id 1 ] node [ id 2 ] edge [ source 1 target 5 ] ]",
            "does not exist",
        ),
        (
            "graph [ node [ id 1 ] node [ id 2 ] edge [ source 1 target 2 ] ]",
            "at least 3",
        ),
        ("graph [ ]", "no nodes"),
        ("graph [ node ]", "has no value"),
    ];
    for (text, needle) in cases {
        let err = parse_gml(text).expect_err(text);
        assert!(err.contains(needle), "{text:?}: {err:?} lacks {needle:?}");
    }
}

fn message(e: GenError) -> String {
    let m = e.to_string();
    // Exercises the std::error::Error impl.
    let _: &dyn std::error::Error = &e;
    m
}

#[test]
fn bad_topology_specs() {
    let cases = [
        ("mesh:4", "expected ba:<n>:<m>"),
        ("ba:10", "ba:<n>:<m>"),
        ("ba:10:0", "m = 0"),
        ("ba:5:5", "m = 5"),
        ("ba:2:1", "n = 2"),
        ("ba:x:1", "\"x\""),
        ("ring:2", "n = 2"),
        ("grid:1x2", "1 x 2"),
        ("grid:0x9", "0 x 9"),
        ("grid:4", "grid:<w>x<h>"),
        ("gml:/nonexistent/file.gml", "/nonexistent/file.gml"),
    ];
    for (spec, needle) in cases {
        let m = message(topology(spec, 0).expect_err(spec));
        assert!(m.contains(needle), "{spec}: {m:?} lacks {needle:?}");
    }
}

#[test]
fn bad_scenarios_and_params() {
    let m = message("fm2xx".parse::<Scenario>().unwrap_err());
    assert!(m.contains("fm2xx") && m.contains("fm2scrr"), "{m}");
    for sc in Scenario::ALL {
        assert_eq!(sc.name().parse::<Scenario>().unwrap(), sc);
    }

    let t = topology("abilene", 0).unwrap();
    let d = Params::default();
    let cases: Vec<(Scenario, Params, &str)> = vec![
        (
            Scenario::Fm2Scrr,
            Params {
                weight_max: 0,
                ..d.clone()
            },
            "weight_max = 0",
        ),
        (
            Scenario::DoubleIgp,
            Params {
                weight_max: 8_388_608,
                ..d.clone()
            },
            "weight_max = 8388608",
        ),
        (
            Scenario::Fm2Scrr,
            Params {
                egresses: Some(0),
                ..d.clone()
            },
            "egresses = 0",
        ),
        (
            Scenario::Fm2Scrr,
            Params {
                egresses: Some(12),
                ..d.clone()
            },
            "egresses = 12",
        ),
        (
            Scenario::DoubleIgp,
            Params {
                egresses: Some(2),
                ..d.clone()
            },
            "does not apply to double-igp",
        ),
        (
            Scenario::Fm2Mcrr,
            Params {
                clusters: Some(11),
                ..d.clone()
            },
            "clusters = 11",
        ),
        (
            Scenario::Fm2Mcrr,
            Params {
                clusters: Some(0),
                ..d.clone()
            },
            "clusters = 0",
        ),
        (
            Scenario::Fm2Scrr,
            Params {
                clusters: Some(2),
                ..d.clone()
            },
            "does not apply to fm2scrr",
        ),
        (
            Scenario::HalveIgp,
            Params {
                flows: 0,
                ..d.clone()
            },
            "flows = 0",
        ),
        (
            Scenario::Acquisition,
            Params {
                shared_prefix: true,
                ..d.clone()
            },
            "shared_prefix",
        ),
        (
            Scenario::Split,
            Params {
                primary_prefix: true,
                ..d.clone()
            },
            "primary_prefix",
        ),
        (
            Scenario::DoubleIgp,
            Params {
                primary_prefix: true,
                ..d.clone()
            },
            "primary_prefix",
        ),
        (
            Scenario::Fm2Mcrr,
            Params {
                directed_updates: true,
                ..d.clone()
            },
            "directed_updates",
        ),
        (
            Scenario::Fm2Msrr,
            Params {
                waypoints_only: true,
                ..d.clone()
            },
            "--primary-prefix",
        ),
    ];
    for (sc, p, needle) in cases {
        let m = message(generate(sc, &t, &p).expect_err(needle));
        assert!(m.contains(needle), "{sc} {p:?}: {m:?} lacks {needle:?}");
        assert!(layout(sc, &t, &p).is_err());
    }
    // The largest allowed values are accepted.
    let p = Params {
        weight_max: 8_388_607,
        egresses: Some(11),
        clusters: Some(10),
        ..d
    };
    let spec = generate(Scenario::Fm2Msrr, &t, &p).unwrap();
    Network::from_spec(&spec).unwrap();
}

#[test]
fn invalid_topology_values() {
    let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let cases = [
        (
            Topology {
                names: names(&["a", "b"]),
                edges: vec![(0, 1)],
            },
            "2 routers",
        ),
        (
            Topology {
                names: names(&["a", "a", "c"]),
                edges: vec![(0, 1), (1, 2)],
            },
            "duplicate",
        ),
        (
            Topology {
                names: names(&["a", "b-c", "d"]),
                edges: vec![(0, 1), (1, 2)],
            },
            "\"b-c\"",
        ),
        (
            Topology {
                names: names(&["a", "*", "d"]),
                edges: vec![(0, 1), (1, 2)],
            },
            "\"*\"",
        ),
        (
            Topology {
                names: names(&["a", "b", "c"]),
                edges: vec![(1, 0), (1, 2)],
            },
            "a < b",
        ),
        (
            Topology {
                names: names(&["a", "b", "c"]),
                edges: vec![(1, 2), (0, 1)],
            },
            "strictly after",
        ),
        (
            Topology {
                names: names(&["a", "b", "c"]),
                edges: vec![(0, 1)],
            },
            "not connected",
        ),
    ];
    for (t, needle) in cases {
        let m = message(generate(Scenario::Fm2Scrr, &t, &Params::default()).unwrap_err());
        assert!(m.contains(needle), "{m:?} lacks {needle:?}");
    }
}
