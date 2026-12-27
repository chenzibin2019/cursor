//! Tests for the spec layer, lowering and validation.

use cursor_model::spec::*;
use cursor_model::*;
use smallvec::smallvec;

const FIG1: &str = include_str!("fixtures/fig1.json");
const FIG3: &str = include_str!("fixtures/fig3.json");

fn base() -> Spec {
    let mut s = Spec::new(["R1", "R2", "R3", "R4"]);
    s.links = vec![
        LinkSpec::new("R1", "R2", 5),
        LinkSpec::asymmetric("R2", "R3", 7, 8),
        LinkSpec::new("R3", "R4", 2),
    ];
    s.ibgp = vec![
        SessionSpec::peer("R1", "R2"),
        SessionSpec::client("R1", "R3"),
    ];
    s.external = vec![
        ExternalSpec::new("R3", "d"),
        ExternalSpec::new("R4", "e").local_pref(200).med(3),
    ];
    s
}

/// An eBGP fabric: a spine, the two fabric switches of a pod in one AS, and a rack on the first
/// of them.
fn fabric() -> Spec {
    let mut s = Spec::new(["S1", "F1", "F2", "T1"]);
    s.asns = vec![
        AsnSpec::new("S1", 4_200_000_000),
        AsnSpec::new("F1", 65_001),
        AsnSpec::new("F2", 65_001),
        AsnSpec::new("T1", 65_101),
    ];
    s.ebgp = vec![
        RouterPair::new("S1", "F1"),
        RouterPair::new("F2", "S1"),
        RouterPair::new("T1", "F1"),
    ];
    s.external = vec![ExternalSpec::new("T1", "rack")];
    s
}

/// The error of [`fabric`] with one update of these deltas each.
fn fabric_err(deltas: Vec<Vec<Delta>>) -> ModelError {
    let mut s = fabric();
    s.updates = deltas
        .into_iter()
        .enumerate()
        .map(|(i, d)| UpdateSpec::new(format!("u{i}"), d))
        .collect();
    Network::from_spec(&s).expect_err("invalid spec")
}

fn with_updates(deltas: Vec<Vec<Delta>>) -> Spec {
    let mut s = base();
    s.updates = deltas
        .into_iter()
        .enumerate()
        .map(|(i, d)| UpdateSpec::new(format!("u{i}"), d))
        .collect();
    s
}

fn lower(deltas: Vec<Vec<Delta>>) -> Network {
    Network::from_spec(&with_updates(deltas)).expect("valid spec")
}

fn err(deltas: Vec<Vec<Delta>>) -> ModelError {
    Network::from_spec(&with_updates(deltas)).expect_err("invalid spec")
}

fn every_delta() -> Vec<Vec<Delta>> {
    vec![
        vec![Delta::set_weight("R1", "R2", 9)],
        vec![Delta::set_weight_directed("R3", "R2", 4)],
        vec![Delta::add_link("R1", "R4", 3)],
        vec![Delta::remove_link("R4", "R3")],
        vec![Delta::add_session("R2", "R4", SessionKind::Client)],
        vec![Delta::remove_session("R2", "R1")],
        vec![Delta::set_session("R3", "R1", SessionKind::Peer)],
        vec![Delta::add_external(
            ExternalSpec::new("R1", "f").as_path_len(2),
        )],
        vec![Delta::remove_external("R3", "d")],
        vec![Delta::set_external(ExternalSpec::new("R4", "e").origin(1))],
    ]
}

// ---------------------------------------------------------------------------------------------
// Spec layer

#[test]
fn fixtures_round_trip() {
    for text in [FIG1, FIG3] {
        let spec = Spec::from_json(text).unwrap();
        assert_eq!(Spec::from_json(&spec.to_json()).unwrap(), spec);
        assert_eq!(Spec::from_json(&spec.to_json_pretty()).unwrap(), spec);
        // Serialization is stable.
        let again = Spec::from_json(&spec.to_json()).unwrap();
        assert_eq!(again.to_json(), spec.to_json());
    }
}

#[test]
fn every_delta_and_property_round_trips() {
    let mut spec = with_updates(every_delta());
    spec.properties = vec![
        PropertySpec::reachability("*", Dst::prefix("*")),
        PropertySpec::waypoint("R1", Dst::router("R3"), "R2"),
        PropertySpec::multipath("R1", Dst::prefix("d"), 2),
    ];
    let json = spec.to_json();
    assert_eq!(Spec::from_json(&json).unwrap(), spec);
    assert_eq!(Spec::from_json(&spec.to_json_pretty()).unwrap(), spec);
    // Externally tagged, snake_case.
    for tag in [
        "\"set_weight\":{",
        "\"add_link\":{",
        "\"remove_link\":{",
        "\"add_session\":{",
        "\"remove_session\":{",
        "\"set_session\":{",
        "\"add_external\":{",
        "\"remove_external\":{",
        "\"set_external\":{",
        "\"reachability\":{",
        "\"waypoint\":{",
        "\"multipath\":{",
        "\"directed\":true",
        "\"kind\":\"client\"",
    ] {
        assert!(json.contains(tag), "{tag} missing from {json}");
    }
    // Defaults are omitted, non-defaults kept.
    assert!(json.contains(r#"{"router":"R3","prefix":"d"}"#), "{json}");
    assert!(json.contains(r#""local_pref":200"#));
    // An undirected set_weight does not print `directed`.
    assert!(json.contains(r#"{"set_weight":{"a":"R1","b":"R2","weight":9}}"#));
}

#[test]
fn ebgp_round_trips() {
    let mut spec = fabric();
    spec.updates = vec![UpdateSpec::new(
        "move",
        vec![Delta::remove_ebgp("T1", "F1"), Delta::add_ebgp("T1", "F2")],
    )];
    let json = spec.to_json();
    assert_eq!(Spec::from_json(&json).unwrap(), spec);
    assert_eq!(Spec::from_json(&spec.to_json_pretty()).unwrap(), spec);
    for text in [
        r#""asns":[{"router":"S1","asn":4200000000},"#,
        r#""links":[],"ebgp":[{"a":"S1","b":"F1"},"#,
        r#"{"remove_ebgp":{"a":"T1","b":"F1"}}"#,
        r#"{"add_ebgp":{"a":"T1","b":"F2"}}"#,
    ] {
        assert!(json.contains(text), "{text} missing from {json}");
    }
    // Specs without eBGP do not mention it.
    let json = base().to_json();
    assert!(!json.contains("asns") && !json.contains("ebgp"), "{json}");
}

#[test]
fn parses_the_design_example() {
    let text = r#"{
      "routers": ["R1", "R2", "R3"],
      "links": [{"a": "R1", "b": "R2", "weight": 5}],
      "ibgp": [{"a": "R1", "b": "R2", "kind": "peer"}, {"a": "R1", "b": "R3", "kind": "client"}],
      "external": [{"router": "R3", "prefix": "d", "local_pref": 100, "as_path_len": 1, "origin": 0, "med": 0}],
      "updates": [{"id": "u1", "deltas": [{"set_weight": {"a": "R1", "b": "R3", "weight": 10}}]}],
      "properties": [{"reachability": {"src": "*", "prefix": "*"}}]
    }"#;
    let spec = Spec::from_json(text).unwrap();
    assert_eq!(spec.external[0].as_path_len, 1);
    assert_eq!(spec.ibgp[1].kind, SessionKind::Client);
    assert_eq!(spec.updates[0].deltas[0], Delta::set_weight("R1", "R3", 10));
}

#[test]
fn external_defaults() {
    let spec =
        Spec::from_json(r#"{"routers":["A"],"links":[],"external":[{"router":"A","prefix":"p"}]}"#)
            .unwrap();
    assert_eq!(spec.external[0], ExternalSpec::new("A", "p"));
    assert_eq!(spec.external[0].attrs(), RouteAttrs::default());
    assert_eq!(
        RouteAttrs::default(),
        RouteAttrs {
            local_pref: 100,
            as_path_len: 0,
            origin: 0,
            med: 0
        }
    );
}

#[test]
fn unknown_fields_are_rejected() {
    let bad = [
        r#"{"routers":[],"links":[],"extra":1}"#,
        r#"{"routers":["A","B"],"links":[{"a":"A","b":"B","wieght":1}]}"#,
        r#"{"routers":["A","B"],"links":[],"ibgp":[{"a":"A","b":"B","kind":"peer","x":0}]}"#,
        r#"{"routers":["A","B"],"links":[],"ibgp":[{"a":"A","b":"B","kind":"reflector"}]}"#,
        r#"{"routers":["A"],"links":[],"external":[{"router":"A","prefix":"p","lp":5}]}"#,
        r#"{"routers":["A","B"],"links":[],"updates":[{"id":"u","deltas":[{"set_wieght":{"a":"A","b":"B","weight":1}}]}]}"#,
        r#"{"routers":["A","B"],"links":[],"updates":[{"id":"u","deltas":[{"remove_link":{"a":"A","b":"B","weight":1}}]}]}"#,
        r#"{"routers":["A","B"],"links":[],"updates":[{"id":"u","deltas":[],"when":0}]}"#,
        r#"{"routers":["A","B"],"links":[],"properties":[{"reachability":{"src":"A","dst":"B","via":"A"}}]}"#,
        r#"{"routers":["A","B"],"links":[],"properties":[{"loop_free":{"src":"A","dst":"B"}}]}"#,
        r#"{"routers":["A"],"links":[],"asns":[{"router":"A","asn":1,"tier":2}]}"#,
        r#"{"routers":["A"],"links":[],"asns":[{"router":"A","asn":4294967296}]}"#,
        r#"{"routers":["A","B"],"links":[],"ebgp":[{"a":"A","b":"B","kind":"peer"}]}"#,
    ];
    for text in bad {
        assert!(Spec::from_json(text).is_err(), "accepted {text}");
        assert!(matches!(Network::from_json(text), Err(ModelError::Json(_))));
    }
    // Missing required fields.
    assert!(Spec::from_json(r#"{"links":[]}"#).is_err());
    assert!(Spec::from_json(r#"{"routers":[]}"#).is_err());
}

// ---------------------------------------------------------------------------------------------
// Lowering

#[test]
fn unchanged_network_is_all_always() {
    let net = lower(vec![]);
    assert_eq!(net.num_routers(), 4);
    assert_eq!(net.num_updates(), 0);
    assert_eq!(net.num_prefixes(), 2);
    assert_eq!(net.num_links(), 6);
    assert_eq!(
        net.links[2],
        Link {
            from: 1,
            to: 2,
            weights: smallvec![(7, Presence::Always)]
        }
    );
    assert_eq!(
        net.links[3],
        Link {
            from: 2,
            to: 1,
            weights: smallvec![(8, Presence::Always)]
        }
    );
    assert_eq!(
        net.sessions[1],
        SessionFact {
            a: 0,
            b: 2,
            kind: SessionKind::Client,
            presence: Presence::Always
        }
    );
    assert_eq!(net.externals[1].attrs.local_pref, 200);
    assert_eq!(net.externals[1].attrs.med, 3);
    assert!(!net.igp_is_dynamic());
    assert!(!net.links_change_existence());
    assert!(!net.bgp_is_dynamic());
}

#[test]
fn every_delta_lowers_to_guarded_facts() {
    use Presence::*;
    let net = lower(every_delta());
    assert_eq!(
        net.updates,
        (0..10).map(|i| format!("u{i}")).collect::<Vec<_>>()
    );
    // u0: set_weight R1-R2 both directions.
    assert_eq!(
        net.links[0].weights.as_slice(),
        &[(5, Before(0)), (9, After(0))]
    );
    assert_eq!(
        net.links[1].weights.as_slice(),
        &[(5, Before(0)), (9, After(0))]
    );
    // u1: set_weight directed R3->R2 only (link 3 is R3 -> R2).
    assert_eq!((net.links[3].from, net.links[3].to), (2, 1));
    assert_eq!(
        net.links[3].weights.as_slice(),
        &[(8, Before(1)), (4, After(1))]
    );
    assert_eq!(net.links[2].weights.as_slice(), &[(7, Always)]);
    // u3: remove_link R4-R3 (given in reverse orientation).
    assert_eq!(net.links[4].weights.as_slice(), &[(2, Before(3))]);
    assert_eq!(net.links[5].weights.as_slice(), &[(2, Before(3))]);
    // u2: add_link R1-R4, appended as links 6 and 7.
    assert_eq!(net.num_links(), 8);
    assert_eq!(
        net.links[6],
        Link {
            from: 0,
            to: 3,
            weights: smallvec![(3, After(2))]
        }
    );
    assert_eq!(
        net.links[7],
        Link {
            from: 3,
            to: 0,
            weights: smallvec![(3, After(2))]
        }
    );
    // Sessions: R1-R2 removed by u5, R1-R3 (client) replaced by u6, R2-R4 added by u4.
    let s = &net.sessions;
    assert_eq!(s.len(), 4);
    assert_eq!(
        s[0],
        SessionFact {
            a: 0,
            b: 1,
            kind: SessionKind::Peer,
            presence: Before(5)
        }
    );
    assert_eq!(
        s[1],
        SessionFact {
            a: 0,
            b: 2,
            kind: SessionKind::Client,
            presence: Before(6)
        }
    );
    assert_eq!(
        s[2],
        SessionFact {
            a: 1,
            b: 3,
            kind: SessionKind::Client,
            presence: After(4)
        }
    );
    assert_eq!(
        s[3],
        SessionFact {
            a: 2,
            b: 0,
            kind: SessionKind::Peer,
            presence: After(6)
        }
    );
    // Externals: d@R3 removed by u8, e@R4 changed by u9, f@R1 added by u7 (new prefix 2).
    assert_eq!(net.prefixes, vec!["d", "e", "f"]);
    let e = &net.externals;
    assert_eq!(e.len(), 4);
    assert_eq!((e[0].router, e[0].prefix, e[0].presence), (2, 0, Before(8)));
    assert_eq!((e[1].router, e[1].prefix, e[1].presence), (3, 1, Before(9)));
    assert_eq!(e[1].attrs.local_pref, 200);
    assert_eq!((e[2].router, e[2].prefix, e[2].presence), (0, 2, After(7)));
    assert_eq!(e[2].attrs.as_path_len, 2);
    assert_eq!((e[3].router, e[3].prefix, e[3].presence), (3, 1, After(9)));
    assert_eq!(
        e[3].attrs,
        RouteAttrs {
            local_pref: 100,
            as_path_len: 0,
            origin: 1,
            med: 0
        }
    );
    assert!(net.igp_is_dynamic());
    assert!(net.links_change_existence());
    assert!(net.bgp_is_dynamic());
}

#[test]
fn ebgp_lowers_to_guarded_facts() {
    use Presence::*;
    let mut spec = fabric();
    let net = Network::from_spec(&spec).unwrap();
    assert_eq!(
        net.asns,
        vec![
            Some(4_200_000_000),
            Some(65_001),
            Some(65_001),
            Some(65_101)
        ]
    );
    assert!(!net.bgp_is_dynamic());
    spec.updates = vec![
        UpdateSpec::new(
            "move",
            vec![
                // The session is T1-F1, removed here in the other orientation.
                Delta::remove_ebgp("F1", "T1"),
                Delta::add_ebgp("F2", "T1"),
            ],
        ),
        UpdateSpec::new("drain", vec![Delta::remove_ebgp("S1", "F1")]),
    ];
    let net = Network::from_spec(&spec).unwrap();
    // Initial sessions in spec order, then those added by updates; orientations as given.
    let facts: Vec<(u32, u32, Presence)> =
        net.ebgp.iter().map(|f| (f.a, f.b, f.presence)).collect();
    assert_eq!(
        facts,
        vec![
            (0, 1, Before(1)),
            (2, 0, Always),
            (3, 1, Before(0)),
            (2, 3, After(0)),
        ]
    );
    assert!(net.bgp_is_dynamic());
    assert!(!net.igp_is_dynamic());
    assert_eq!((net.num_links(), net.sessions.len()), (0, 0));
    // A network without AS numbers has a slot per router all the same.
    assert_eq!(lower(vec![]).asns, vec![None; 4]);
}

#[test]
fn set_session_in_reverse_orientation_replaces_the_session() {
    // The existing session is R1 -> R3 (R3 client of R1); the update makes R1 a client of R3.
    let net = lower(vec![vec![Delta::set_session(
        "R3",
        "R1",
        SessionKind::Client,
    )]]);
    assert_eq!(net.sessions[1].presence, Presence::Before(0));
    assert_eq!(
        net.sessions[2],
        SessionFact {
            a: 2,
            b: 0,
            kind: SessionKind::Client,
            presence: Presence::After(0)
        }
    );
}

#[test]
fn dynamic_helpers() {
    // A weight change makes the IGP dynamic without changing link existence.
    let net = lower(vec![vec![Delta::set_weight("R1", "R2", 1)]]);
    assert!(net.igp_is_dynamic());
    assert!(!net.links_change_existence());
    assert!(!net.bgp_is_dynamic());
    let net = lower(vec![vec![Delta::remove_link("R1", "R2")]]);
    assert!(net.links_change_existence());
    let net = lower(vec![vec![Delta::remove_session("R1", "R2")]]);
    assert!(!net.igp_is_dynamic());
    assert!(net.bgp_is_dynamic());
    let net = lower(vec![vec![Delta::remove_external("R4", "e")]]);
    assert!(net.bgp_is_dynamic());
}

#[test]
fn one_update_may_hold_many_deltas() {
    let net = lower(vec![vec![
        Delta::set_weight_directed("R1", "R2", 1),
        Delta::set_weight_directed("R2", "R1", 2),
        Delta::remove_session("R1", "R2"),
    ]]);
    assert_eq!(net.links[0].weights[1], (1, Presence::After(0)));
    assert_eq!(net.links[1].weights[1], (2, Presence::After(0)));
    assert_eq!(net.sessions[0].presence, Presence::Before(0));
}

#[test]
fn csr_of_incoming_and_outgoing_links() {
    let net = lower(vec![vec![Delta::add_link("R4", "R1", 3)]]);
    let inc = net.incoming();
    let out = net.outgoing();
    assert_eq!(inc.rows(), 4);
    for r in 0..4u32 {
        let want_in: Vec<u32> = (0..net.num_links() as u32)
            .filter(|&l| net.links[l as usize].to == r)
            .collect();
        let want_out: Vec<u32> = (0..net.num_links() as u32)
            .filter(|&l| net.links[l as usize].from == r)
            .collect();
        assert_eq!(inc.get(r), want_in.as_slice());
        assert_eq!(out.get(r), want_out.as_slice());
    }
    assert_eq!(inc.get(0), &[1, 6]);
}

#[test]
fn property_expansion_order_and_dedup() {
    let mut spec = base();
    spec.properties = vec![
        PropertySpec::reachability("*", Dst::router("R2")),
        PropertySpec::waypoint("R1", Dst::router("*"), "R2"),
        PropertySpec::reachability("R4", Dst::router("R2")), // duplicate of an earlier instance
        PropertySpec::multipath("*", Dst::prefix("*"), 2),
    ];
    let net = Network::from_spec(&spec).unwrap();
    let text: Vec<String> = net
        .properties
        .iter()
        .map(|p| net.describe_property(p))
        .collect();
    assert_eq!(
        text,
        vec![
            "reachability R1 -> R2",
            "reachability R3 -> R2",
            "reachability R4 -> R2",
            "waypoint R1 -> R2 via R2",
            "waypoint R1 -> R3 via R2",
            "waypoint R1 -> R4 via R2",
            "multipath R1 -> prefix d with at least 2 paths",
            "multipath R1 -> prefix e with at least 2 paths",
            "multipath R2 -> prefix d with at least 2 paths",
            "multipath R2 -> prefix e with at least 2 paths",
            "multipath R3 -> prefix d with at least 2 paths",
            "multipath R3 -> prefix e with at least 2 paths",
            "multipath R4 -> prefix d with at least 2 paths",
            "multipath R4 -> prefix e with at least 2 paths",
        ]
    );
    assert_eq!(
        net.properties[4],
        Property {
            src: 0,
            dst: Target::Router(2),
            kind: PropertyKind::Waypoint { via: 1 }
        }
    );
}

#[test]
fn names_for_diagnostics() {
    let net = lower(every_delta());
    assert_eq!(net.update_name(3), "u3");
    assert_eq!(net.router_name(2), "R3");
    assert_eq!(net.prefix_name(2), "f");
    assert_eq!(net.find_router("R4"), Some(3));
    assert_eq!(net.find_update("u9"), Some(9));
    assert_eq!(net.find_prefix("zz"), None);
    assert_eq!(net.describe_presence(Presence::Before(2)), "before u2");
    assert_eq!(net.describe_presence(Presence::After(0)), "after u0");
    assert_eq!(net.describe_presence(Presence::Always), "always");
}

// ---------------------------------------------------------------------------------------------
// Validation

fn display(e: &ModelError) -> String {
    e.to_string()
}

#[test]
fn duplicate_names() {
    let mut s = base();
    s.routers.push("R2".into());
    let e = Network::from_spec(&s).unwrap_err();
    assert_eq!(e, ModelError::DuplicateRouter { name: "R2".into() });
    assert!(display(&e).contains("R2"));

    let mut s = base();
    s.updates = vec![UpdateSpec::new("x", vec![]), UpdateSpec::new("x", vec![])];
    let e = Network::from_spec(&s).unwrap_err();
    assert_eq!(e, ModelError::DuplicateUpdate { name: "x".into() });
    assert!(display(&e).contains("\"x\""));
}

#[test]
fn unknown_routers_and_prefixes() {
    let mut s = base();
    s.links.push(LinkSpec::new("R1", "R9", 1));
    let e = Network::from_spec(&s).unwrap_err();
    assert!(matches!(&e, ModelError::UnknownRouter { name, .. } if name == "R9"));
    assert!(display(&e).contains("R9") && display(&e).contains("link 3"));

    let mut s = base();
    s.ibgp.push(SessionSpec::peer("X", "R1"));
    assert!(
        matches!(Network::from_spec(&s), Err(ModelError::UnknownRouter { name, .. }) if name == "X")
    );

    let mut s = base();
    s.external.push(ExternalSpec::new("Y", "d"));
    assert!(
        matches!(Network::from_spec(&s), Err(ModelError::UnknownRouter { name, .. }) if name == "Y")
    );

    let e = err(vec![vec![Delta::remove_session("R1", "Q")]]);
    assert!(
        matches!(&e, ModelError::UnknownRouter { name, context } if name == "Q" && context.contains("u0"))
    );
    assert!(display(&e).contains("\"u0\""));

    let mut s = base();
    s.properties
        .push(PropertySpec::waypoint("R1", Dst::router("R2"), "R7"));
    assert!(
        matches!(Network::from_spec(&s), Err(ModelError::UnknownRouter { name, .. }) if name == "R7")
    );

    let mut s = base();
    s.properties
        .push(PropertySpec::reachability("R0", Dst::router("R2")));
    assert!(
        matches!(Network::from_spec(&s), Err(ModelError::UnknownRouter { name, .. }) if name == "R0")
    );

    let mut s = base();
    s.properties
        .push(PropertySpec::reachability("*", Dst::prefix("nope")));
    let e = Network::from_spec(&s).unwrap_err();
    assert!(matches!(&e, ModelError::UnknownPrefix { name, .. } if name == "nope"));
    assert!(display(&e).contains("nope") && display(&e).contains("property 0"));
}

#[test]
fn self_loops() {
    let mut s = base();
    s.links.push(LinkSpec::new("R2", "R2", 1));
    assert!(
        matches!(Network::from_spec(&s), Err(ModelError::SelfLoop { router, .. }) if router == "R2")
    );
    let mut s = base();
    s.ibgp.push(SessionSpec::peer("R4", "R4"));
    assert!(
        matches!(Network::from_spec(&s), Err(ModelError::SelfLoop { router, .. }) if router == "R4")
    );
    let e = err(vec![vec![Delta::add_link("R3", "R3", 1)]]);
    assert!(matches!(e, ModelError::SelfLoop { .. }));
}

#[test]
fn duplicate_elements() {
    let mut s = base();
    s.links.push(LinkSpec::new("R2", "R1", 1));
    let e = Network::from_spec(&s).unwrap_err();
    assert_eq!(
        e,
        ModelError::DuplicateLink {
            a: "R2".into(),
            b: "R1".into()
        }
    );
    let mut s = base();
    s.ibgp.push(SessionSpec::client("R3", "R1"));
    assert!(matches!(
        Network::from_spec(&s),
        Err(ModelError::DuplicateSession { .. })
    ));
    let mut s = base();
    s.external.push(ExternalSpec::new("R3", "d").med(5));
    let e = Network::from_spec(&s).unwrap_err();
    assert_eq!(
        e,
        ModelError::DuplicateExternal {
            router: "R3".into(),
            prefix: "d".into()
        }
    );
    assert!(display(&e).contains("R3") && display(&e).contains("\"d\""));
}

#[test]
fn bad_as_numbers() {
    let mut s = fabric();
    s.asns.push(AsnSpec::new("T9", 1));
    let e = Network::from_spec(&s).unwrap_err();
    assert!(matches!(&e, ModelError::UnknownRouter { name, .. } if name == "T9"));
    assert!(display(&e).contains("AS number 4"), "{e}");
    // A second number for a router, the same or another one.
    for asn in [65_101, 65_102] {
        let mut s = fabric();
        s.asns.push(AsnSpec::new("T1", asn));
        let e = Network::from_spec(&s).unwrap_err();
        assert_eq!(
            e,
            ModelError::DuplicateAsn {
                router: "T1".into()
            }
        );
        assert!(display(&e).contains("\"T1\""));
    }
    for asn in RESERVED_ASNS {
        let mut s = fabric();
        s.asns[3].asn = asn;
        let e = Network::from_spec(&s).unwrap_err();
        assert_eq!(
            e,
            ModelError::ReservedAsn {
                router: "T1".into(),
                asn
            }
        );
        assert!(display(&e).contains(&asn.to_string()));
    }
    // The ends of the private ranges are fine, and so is the number of a router that is not a
    // neighbour (S1 has the third one).
    for asn in [64_512, 65_534, 4_200_000_000, 4_294_967_294] {
        let mut s = fabric();
        s.asns[3].asn = asn;
        assert_eq!(Network::from_spec(&s).unwrap().asns[3], Some(asn));
    }
}

#[test]
fn bad_ebgp_sessions() {
    let mut s = fabric();
    s.ebgp.push(RouterPair::new("F1", "S1"));
    let e = Network::from_spec(&s).unwrap_err();
    assert_eq!(
        e,
        ModelError::DuplicateEbgp {
            a: "F1".into(),
            b: "S1".into()
        }
    );
    assert!(display(&e).contains("eBGP"));

    let mut s = fabric();
    s.ebgp.push(RouterPair::new("S1", "S1"));
    let e = Network::from_spec(&s).unwrap_err();
    assert!(matches!(&e, ModelError::SelfLoop { router, .. } if router == "S1"));

    let mut s = fabric();
    s.ebgp.push(RouterPair::new("S1", "X"));
    let e = Network::from_spec(&s).unwrap_err();
    assert!(matches!(&e, ModelError::UnknownRouter { name, .. } if name == "X"));

    // Both routers need an AS number, in the initial configuration and in an update.
    let mut s = fabric();
    s.asns.pop();
    let e = Network::from_spec(&s).unwrap_err();
    assert!(matches!(&e, ModelError::MissingAsn { router, .. } if router == "T1"));
    assert!(display(&e).contains("eBGP session 2 (T1-F1)"), "{e}");
    s.ebgp.pop();
    s.updates = vec![UpdateSpec::new("u0", vec![Delta::add_ebgp("F1", "T1")])];
    let e = Network::from_spec(&s).unwrap_err();
    assert!(matches!(&e, ModelError::MissingAsn { router, .. } if router == "T1"));
    assert!(display(&e).contains("update \"u0\""), "{e}");

    // eBGP between two ASes only, iBGP inside one only.
    let mut s = fabric();
    s.ebgp.push(RouterPair::new("F1", "F2"));
    let e = Network::from_spec(&s).unwrap_err();
    assert!(matches!(&e, ModelError::WrongSessionType { asn_a, asn_b, .. } if asn_a == asn_b));
    assert!(display(&e).contains("both in AS 65001"), "{e}");
    assert_eq!(
        std::mem::discriminant(&e),
        std::mem::discriminant(&fabric_err(vec![vec![Delta::add_ebgp("F2", "F1")]]))
    );
    let mut s = fabric();
    s.ibgp.push(SessionSpec::peer("F1", "F2"));
    assert!(Network::from_spec(&s).is_ok());
    s.ibgp.push(SessionSpec::peer("F1", "T1"));
    let e = Network::from_spec(&s).unwrap_err();
    assert!(matches!(&e, ModelError::WrongSessionType { asn_a, asn_b, .. } if asn_a != asn_b));
    assert!(
        display(&e).contains("65001") && display(&e).contains("65101"),
        "{e}"
    );
    let e = fabric_err(vec![vec![Delta::add_session(
        "T1",
        "F1",
        SessionKind::Peer,
    )]]);
    assert!(matches!(e, ModelError::WrongSessionType { .. }));
    // Without AS numbers an iBGP session needs no check (`base` has none).
    assert!(Network::from_spec(&base()).is_ok());
}

#[test]
fn bad_ebgp_deltas() {
    // F2-T1 is not a session of the initial configuration, S1-F2 is.
    let e = fabric_err(vec![vec![Delta::remove_ebgp("F2", "T1")]]);
    assert!(matches!(&e, ModelError::Missing { update, .. } if update == "u0"));
    assert!(display(&e).contains("eBGP session F2-T1"), "{e}");
    let e = fabric_err(vec![vec![Delta::add_ebgp("S1", "F2")]]);
    assert!(matches!(&e, ModelError::AlreadyExists { update, .. } if update == "u0"));
    assert!(display(&e).contains("eBGP session S1-F2"), "{e}");
    let e = fabric_err(vec![vec![Delta::add_ebgp("S1", "S1")]]);
    assert!(matches!(e, ModelError::SelfLoop { .. }));
    for (a, b) in [
        (Delta::remove_ebgp("S1", "F1"), Delta::add_ebgp("F1", "S1")),
        (
            Delta::remove_ebgp("S1", "F1"),
            Delta::remove_ebgp("F1", "S1"),
        ),
        (Delta::add_ebgp("T1", "F2"), Delta::remove_ebgp("F2", "T1")),
        (Delta::add_ebgp("T1", "F2"), Delta::add_ebgp("F2", "T1")),
    ] {
        let e = fabric_err(vec![vec![a.clone()], vec![b.clone()]]);
        assert!(
            matches!(&e, ModelError::TouchedTwice { first, second, .. } if first == "u0" && second == "u1"),
            "{a:?} then {b:?}: {e:?}"
        );
        let e = fabric_err(vec![vec![a.clone(), b.clone()]]);
        assert!(
            matches!(&e, ModelError::TouchedTwice { first, second, .. } if first == "u0" && second == "u0"),
            "{a:?} with {b:?}: {e:?}"
        );
    }
}

#[test]
fn weights_out_of_range() {
    for w in [0, MAX_WEIGHT + 1] {
        let mut s = base();
        s.links.push(LinkSpec::new("R1", "R4", w));
        assert!(
            matches!(Network::from_spec(&s), Err(ModelError::WeightOutOfRange { weight, .. }) if weight == w)
        );
        let mut s = base();
        s.links.push(LinkSpec::asymmetric("R1", "R4", 1, w));
        assert!(matches!(
            Network::from_spec(&s),
            Err(ModelError::WeightOutOfRange { .. })
        ));
        let e = err(vec![vec![Delta::set_weight("R1", "R2", w)]]);
        assert!(matches!(e, ModelError::WeightOutOfRange { .. }));
        let e = err(vec![vec![Delta::add_link("R1", "R4", w)]]);
        assert!(matches!(e, ModelError::WeightOutOfRange { .. }));
    }
    // The bounds themselves are fine.
    let mut s = base();
    s.links
        .push(LinkSpec::asymmetric("R1", "R4", MIN_WEIGHT, MAX_WEIGHT));
    assert!(Network::from_spec(&s).is_ok());
}

#[test]
fn bad_link_weight_shapes() {
    let mut s = base();
    let mut l = LinkSpec::new("R1", "R4", 1);
    l.weight_ab = Some(2);
    s.links.push(l);
    assert!(matches!(
        Network::from_spec(&s),
        Err(ModelError::BadLinkWeights { .. })
    ));
    let mut s = base();
    let mut l = LinkSpec::new("R1", "R4", 1);
    l.weight = None;
    s.links.push(l);
    assert!(matches!(
        Network::from_spec(&s),
        Err(ModelError::BadLinkWeights { .. })
    ));
    let mut l = LinkSpec::asymmetric("R1", "R4", 1, 2);
    l.weight_ba = None;
    let e = err(vec![vec![Delta::AddLink(l)]]);
    assert!(matches!(e, ModelError::BadLinkWeights { .. }));
}

#[test]
fn changing_what_does_not_exist() {
    let cases = vec![
        Delta::set_weight("R1", "R3", 4),
        Delta::set_weight_directed("R1", "R4", 4),
        Delta::remove_link("R2", "R4"),
        Delta::remove_session("R3", "R4"),
        Delta::set_session("R2", "R3", SessionKind::Peer),
        Delta::remove_external("R1", "d"),
        Delta::remove_external("R3", "unknown"),
        Delta::set_external(ExternalSpec::new("R4", "d")),
        Delta::set_external(ExternalSpec::new("R4", "unknown")),
    ];
    for d in cases {
        let e = err(vec![vec![d.clone()]]);
        assert!(
            matches!(&e, ModelError::Missing { update, .. } if update == "u0"),
            "{d:?}: {e:?}"
        );
        assert!(display(&e).contains("does not exist"));
    }
}

#[test]
fn adding_what_exists() {
    let cases = vec![
        Delta::add_link("R2", "R1", 4),
        Delta::add_session("R2", "R1", SessionKind::Client),
        Delta::add_external(ExternalSpec::new("R3", "d")),
    ];
    for d in cases {
        let e = err(vec![vec![d.clone()]]);
        assert!(
            matches!(&e, ModelError::AlreadyExists { update, .. } if update == "u0"),
            "{d:?}: {e:?}"
        );
        assert!(display(&e).contains("already exists"));
    }
}

#[test]
fn element_touched_by_two_updates() {
    let pairs = vec![
        (
            Delta::set_weight("R1", "R2", 1),
            Delta::set_weight("R2", "R1", 2),
        ),
        (
            Delta::set_weight_directed("R1", "R2", 1),
            Delta::set_weight("R1", "R2", 2),
        ),
        (
            Delta::set_weight("R1", "R2", 1),
            Delta::remove_link("R1", "R2"),
        ),
        (
            Delta::remove_link("R1", "R2"),
            Delta::add_link("R1", "R2", 3),
        ),
        (
            Delta::add_link("R1", "R4", 3),
            Delta::set_weight_directed("R4", "R1", 2),
        ),
        (
            Delta::add_link("R1", "R4", 3),
            Delta::remove_link("R1", "R4"),
        ),
        (
            Delta::remove_session("R1", "R2"),
            Delta::add_session("R1", "R2", SessionKind::Peer),
        ),
        (
            Delta::set_session("R1", "R3", SessionKind::Peer),
            Delta::remove_session("R3", "R1"),
        ),
        (
            Delta::add_session("R2", "R4", SessionKind::Peer),
            Delta::set_session("R4", "R2", SessionKind::Client),
        ),
        (
            Delta::remove_external("R3", "d"),
            Delta::add_external(ExternalSpec::new("R3", "d")),
        ),
        (
            Delta::set_external(ExternalSpec::new("R3", "d").med(1)),
            Delta::set_external(ExternalSpec::new("R3", "d").med(2)),
        ),
        (
            Delta::add_external(ExternalSpec::new("R1", "z")),
            Delta::remove_external("R1", "z"),
        ),
    ];
    for (a, b) in pairs {
        let e = err(vec![vec![a.clone()], vec![b.clone()]]);
        assert!(
            matches!(&e, ModelError::TouchedTwice { first, second, .. } if first == "u0" && second == "u1"),
            "{a:?} then {b:?}: {e:?}"
        );
        let text = display(&e);
        assert!(text.contains("\"u0\"") && text.contains("\"u1\""), "{text}");
        // The same two deltas inside one update are rejected too.
        let e = err(vec![vec![a.clone(), b.clone()]]);
        assert!(
            matches!(&e, ModelError::TouchedTwice { first, second, .. } if first == "u0" && second == "u0"),
            "{a:?} with {b:?}: {e:?}"
        );
    }
    // Opposite directions of one link are separate elements.
    lower(vec![
        vec![Delta::set_weight_directed("R1", "R2", 1)],
        vec![Delta::set_weight_directed("R2", "R1", 1)],
    ]);
}

#[test]
fn bad_properties() {
    let mut s = base();
    s.properties
        .push(PropertySpec::Reachability(ReachabilitySpec {
            src: "R1".into(),
            dst: Some("R2".into()),
            prefix: Some("d".into()),
        }));
    assert!(matches!(
        Network::from_spec(&s),
        Err(ModelError::BadProperty { index: 0, .. })
    ));
    let mut s = base();
    s.properties
        .push(PropertySpec::Reachability(ReachabilitySpec {
            src: "R1".into(),
            dst: None,
            prefix: None,
        }));
    assert!(matches!(
        Network::from_spec(&s),
        Err(ModelError::BadProperty { index: 0, .. })
    ));
    let mut s = base();
    s.properties
        .push(PropertySpec::reachability("*", Dst::prefix("*")));
    s.properties
        .push(PropertySpec::multipath("R1", Dst::router("R2"), 0));
    let e = Network::from_spec(&s).unwrap_err();
    assert!(matches!(e, ModelError::BadProperty { index: 1, .. }));
    assert!(display(&e).contains("property 1"));
    let mut s = base();
    s.properties
        .push(PropertySpec::waypoint("R1", Dst::router("R2"), "*"));
    assert!(matches!(
        Network::from_spec(&s),
        Err(ModelError::BadProperty { .. })
    ));
    let mut s = base();
    s.properties
        .push(PropertySpec::reachability("R2", Dst::router("R2")));
    assert!(matches!(
        Network::from_spec(&s),
        Err(ModelError::BadProperty { .. })
    ));
}

// ---------------------------------------------------------------------------------------------
// Paper examples

#[test]
fn fig3_fixture() {
    use Presence::*;
    let net = Network::from_json(FIG3).unwrap();
    assert_eq!(net.routers, vec!["R1", "R2", "R3"]);
    assert_eq!(net.updates, vec!["u1", "u2"]);
    assert_eq!(net.num_links(), 6);
    // R1-R3 (links 2, 3) changes under u1; R1-R2 (links 0, 1) under u2; R2-R3 is static.
    assert_eq!(
        net.links[0].weights.as_slice(),
        &[(5, Before(1)), (1, After(1))]
    );
    assert_eq!(
        net.links[1].weights.as_slice(),
        &[(5, Before(1)), (1, After(1))]
    );
    assert_eq!(
        net.links[2].weights.as_slice(),
        &[(20, Before(0)), (10, After(0))]
    );
    assert_eq!(
        net.links[3].weights.as_slice(),
        &[(20, Before(0)), (10, After(0))]
    );
    assert_eq!(net.links[4].weights.as_slice(), &[(17, Always)]);
    assert_eq!(
        net.properties,
        vec![Property {
            src: 2,
            dst: Target::Router(0),
            kind: PropertyKind::Waypoint { via: 1 }
        }]
    );
    assert!(net.igp_is_dynamic());
    assert!(!net.links_change_existence());
    assert!(!net.bgp_is_dynamic());
}

#[test]
fn fig1_fixture() {
    use Presence::*;
    let net = Network::from_json(FIG1).unwrap();
    assert_eq!(
        net.updates,
        vec!["rm-R1-R4", "rm-R2-R3", "rm-R3-R4", "rr-R1-R3", "rr-R2-R4"]
    );
    assert_eq!(net.num_links(), 12);
    assert!(!net.igp_is_dynamic());
    assert!(net.bgp_is_dynamic());
    let s: Vec<(u32, u32, SessionKind, Presence)> = net
        .sessions
        .iter()
        .map(|f| (f.a, f.b, f.kind, f.presence))
        .collect();
    use SessionKind::*;
    assert_eq!(
        s,
        vec![
            (0, 1, Peer, Always),
            (0, 2, Peer, Before(3)),
            (0, 3, Peer, Before(0)),
            (1, 2, Peer, Before(1)),
            (1, 3, Peer, Before(4)),
            (2, 3, Peer, Before(2)),
            (0, 2, Client, After(3)),
            (1, 3, Client, After(4)),
        ]
    );
    assert_eq!(net.prefixes, vec!["d"]);
    assert_eq!(net.externals.len(), 1);
    assert_eq!(net.externals[0].router, 2);
    assert_eq!(net.properties.len(), 4);
    for (i, p) in net.properties.iter().enumerate() {
        assert_eq!(
            *p,
            Property {
                src: i as u32,
                dst: Target::Prefix(0),
                kind: PropertyKind::Reachability
            }
        );
    }
    assert_eq!(
        net.describe_property(&net.properties[1]),
        "reachability R2 -> prefix d"
    );
}
