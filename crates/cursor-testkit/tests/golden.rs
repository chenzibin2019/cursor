//! Golden cases: the paper's Fig. 3, a triangle with three weight changes, and small networks
//! whose links are added or removed, each with violations worked out by hand.

use cursor_bdd::Bdd;
use cursor_core::fwd::{waypoint_violation, FwdScratch};
use cursor_core::igp::{run, Graph, IgpOptions, IgpScratch, LabelDag};
use cursor_core::sym::Ctx;
use cursor_core::{analyze, synthesize, Corner, Error, Options, UnsafeInstance};
use cursor_model::spec::{Delta, Dst, LinkSpec, PropertySpec, UpdateSpec};
use cursor_model::{Network, Spec};
use cursor_rules::Lit;

fn clauses(db: &cursor_rules::ClauseDb) -> Vec<(Vec<Lit>, u32)> {
    db.iter().map(|(c, p)| (c.to_vec(), p)).collect()
}

fn spec(routers: &[&str], links: &[(&str, &str, u32)]) -> Spec {
    let mut s = Spec::new(routers.iter().copied());
    for &(a, b, w) in links {
        s.links.push(LinkSpec::new(a, b, w));
    }
    s
}

#[test]
fn fig3() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../cursor-model/tests/fixtures/fig3.json"
    );
    let net = Network::from_json(&std::fs::read_to_string(path).unwrap()).unwrap();
    let r = |n: &str| net.find_router(n).unwrap();
    let u = |n: &str| net.find_update(n).unwrap();
    let g = Graph::from_network(&net);
    let mut ctx = Ctx::new(net.num_updates());
    let mut dag = LabelDag::new();
    run(
        &mut ctx,
        &g,
        r("R1"),
        &[],
        &IgpOptions::default(),
        &mut IgpScratch::new(),
        &mut dag,
    )
    .unwrap();
    let u1 = ctx.lit(u("u1"), true);
    let u2 = ctx.lit(u("u2"), true);
    let costs = |dag: &LabelDag, x| -> Vec<(u64, Bdd)> {
        dag.labels_of(x).map(|l| (l.cost, l.guard)).collect()
    };
    // R2: 1 under u2, 5 otherwise.
    assert_eq!(costs(&dag, r("R2")), vec![(1, u2), (5, !u2)]);
    // R3: 10 under u1, 18 under NOT u1 AND u2, 20 under NOT u1 AND NOT u2.
    let c18 = ctx.mgr.and_not(u2, u1);
    let either = ctx.mgr.or(u1, u2);
    assert_eq!(
        costs(&dag, r("R3")),
        vec![(10, u1), (18, c18), (20, !either)]
    );
    // Waypoint R3 -> R1 via R2: violated in u1 OR NOT u2.
    let viol = waypoint_violation(&mut ctx.mgr, &dag, r("R3"), r("R2"), &mut FwdScratch::new());
    let want = ctx.mgr.or(u1, !u2);
    assert_eq!(viol, want);

    // Violated in the initial and in the target configuration.
    let both = vec![
        UnsafeInstance {
            instance: 0,
            corner: Corner::Initial,
        },
        UnsafeInstance {
            instance: 0,
            corner: Corner::Target,
        },
    ];
    let an = analyze(&net, &Options::default()).unwrap();
    assert_eq!(an.unsafe_instances, both);
    assert!(an.clauses.is_empty());
    assert_eq!(
        synthesize(&net, &Options::default()),
        Err(Error::Unsafe { instances: both })
    );
}

#[test]
fn triangle() {
    // a: R3-R2 4 -> 8, b: R2-R1 4 -> 8, c: R3-R1 9 -> 18; waypoint R3 -> R1 via R2.
    let mut s = spec(
        &["R1", "R2", "R3"],
        &[("R3", "R2", 4), ("R2", "R1", 4), ("R3", "R1", 9)],
    );
    s.updates
        .push(UpdateSpec::new("a", vec![Delta::set_weight("R3", "R2", 8)]));
    s.updates
        .push(UpdateSpec::new("b", vec![Delta::set_weight("R2", "R1", 8)]));
    s.updates.push(UpdateSpec::new(
        "c",
        vec![Delta::set_weight("R3", "R1", 18)],
    ));
    s.properties
        .push(PropertySpec::waypoint("R3", Dst::router("R1"), "R2"));
    let net = Network::from_spec(&s).unwrap();
    let an = analyze(&net, &Options::default()).unwrap();
    assert!(an.unsafe_instances.is_empty());
    // Violation NOT c AND (a OR b): clauses a AND NOT c, b AND NOT c.
    assert_eq!(
        clauses(&an.clauses),
        vec![
            (vec![Lit::pos(0), Lit::neg(2)], 0),
            (vec![Lit::pos(1), Lit::neg(2)], 0)
        ]
    );
    let out = synthesize(&net, &Options::default()).unwrap();
    assert_eq!(out.levels, vec![vec![2], vec![0, 1]]);
    assert_eq!(out.sequence, vec![2, 0, 1]);
}

#[test]
fn make_before_break() {
    // R2 reaches R1 over R1-R2; `cut` removes that link, `add` adds R2-R3 (R3-R1 exists).
    // Reachability R2 -> R1 is violated in `cut AND NOT add`: add first.
    let mut s = spec(&["R1", "R2", "R3"], &[("R1", "R2", 1), ("R1", "R3", 1)]);
    s.updates
        .push(UpdateSpec::new("cut", vec![Delta::remove_link("R1", "R2")]));
    s.updates
        .push(UpdateSpec::new("add", vec![Delta::add_link("R2", "R3", 1)]));
    s.properties
        .push(PropertySpec::reachability("R2", Dst::router("R1")));
    let net = Network::from_spec(&s).unwrap();
    let an = analyze(&net, &Options::default()).unwrap();
    assert_eq!(
        clauses(&an.clauses),
        vec![(vec![Lit::pos(0), Lit::neg(1)], 0)]
    );
    assert_eq!(an.stats.tasks, 1);
    let out = synthesize(&net, &Options::default()).unwrap();
    assert_eq!(out.levels, vec![vec![1], vec![0]]);
}

#[test]
fn ring_with_two_cuts_and_a_chord() {
    // Ring R1-R2-R3-R4-R1. `cut12` and `cut34` remove two ring links, `add13` adds R1-R3.
    // R2 and R3 lose R1 exactly in `cut12 AND cut34 AND NOT add13`; R4 always reaches R1.
    let mut s = spec(
        &["R1", "R2", "R3", "R4"],
        &[
            ("R1", "R2", 1),
            ("R2", "R3", 1),
            ("R3", "R4", 1),
            ("R4", "R1", 1),
        ],
    );
    s.updates.push(UpdateSpec::new(
        "cut12",
        vec![Delta::remove_link("R1", "R2")],
    ));
    s.updates.push(UpdateSpec::new(
        "cut34",
        vec![Delta::remove_link("R3", "R4")],
    ));
    s.updates.push(UpdateSpec::new(
        "add13",
        vec![Delta::add_link("R1", "R3", 7)],
    ));
    s.properties
        .push(PropertySpec::reachability("*", Dst::router("R1")));
    let net = Network::from_spec(&s).unwrap();
    // Instances: R2, R3, R4 towards R1.
    assert_eq!(net.properties.len(), 3);
    let clause = vec![Lit::pos(0), Lit::pos(1), Lit::neg(2)];
    let an = analyze(&net, &Options::default()).unwrap();
    assert!(an.unsafe_instances.is_empty());
    assert_eq!(
        clauses(&an.clauses),
        vec![(clause.clone(), 0), (clause.clone(), 1)]
    );
    let out = synthesize(&net, &Options::default()).unwrap();
    assert_eq!(clauses(&out.clauses), vec![(clause, 0)]);
    assert_eq!(out.levels, vec![vec![2], vec![0, 1]]);
}

#[test]
fn removed_shortcut_breaks_waypoint_in_target() {
    // R3 -> R1 via R2 costs 2, directly 5. Removing R1-R2 leaves only the direct link, so the
    // target configuration violates the waypoint.
    let mut s = spec(
        &["R1", "R2", "R3"],
        &[("R1", "R2", 1), ("R2", "R3", 1), ("R1", "R3", 5)],
    );
    s.updates
        .push(UpdateSpec::new("cut", vec![Delta::remove_link("R1", "R2")]));
    s.properties
        .push(PropertySpec::waypoint("R3", Dst::router("R1"), "R2"));
    let net = Network::from_spec(&s).unwrap();
    let target = vec![UnsafeInstance {
        instance: 0,
        corner: Corner::Target,
    }];
    let an = analyze(&net, &Options::default()).unwrap();
    assert_eq!(an.unsafe_instances, target);
    assert_eq!(
        synthesize(&net, &Options::default()),
        Err(Error::Unsafe { instances: target })
    );
}

#[test]
fn multipath_needs_new_path_before_cut() {
    // R3 has two paths of cost 2 to R1 (over R2 and over R4). `cut` removes R3-R4, `add` adds
    // R3-R5 (R5-R1 exists): two paths are lost exactly in `cut AND NOT add`.
    let mut s = spec(
        &["R1", "R2", "R3", "R4", "R5"],
        &[
            ("R1", "R2", 1),
            ("R2", "R3", 1),
            ("R3", "R4", 1),
            ("R4", "R1", 1),
            ("R5", "R1", 1),
        ],
    );
    s.updates
        .push(UpdateSpec::new("cut", vec![Delta::remove_link("R3", "R4")]));
    s.updates
        .push(UpdateSpec::new("add", vec![Delta::add_link("R3", "R5", 1)]));
    s.properties
        .push(PropertySpec::multipath("R3", Dst::router("R1"), 2));
    let net = Network::from_spec(&s).unwrap();
    let an = analyze(&net, &Options::default()).unwrap();
    assert_eq!(
        clauses(&an.clauses),
        vec![(vec![Lit::pos(0), Lit::neg(1)], 0)]
    );
    let out = synthesize(&net, &Options::default()).unwrap();
    assert_eq!(out.sequence, vec![1, 0]);
    // Without ECMP there is never more than one path: violated everywhere.
    let no_ecmp = Options {
        ecmp: false,
        ..Options::default()
    };
    let an = analyze(&net, &no_ecmp).unwrap();
    assert_eq!(an.unsafe_instances.len(), 2);
}

#[test]
fn static_reachability_is_decided_without_tasks() {
    // R3 is isolated and nothing changes that: violated everywhere, no task needed.
    let mut s = spec(&["R1", "R2", "R3"], &[("R1", "R2", 3)]);
    s.updates
        .push(UpdateSpec::new("w", vec![Delta::set_weight("R1", "R2", 4)]));
    s.properties
        .push(PropertySpec::reachability("R2", Dst::router("R1")));
    s.properties
        .push(PropertySpec::reachability("R3", Dst::router("R1")));
    let net = Network::from_spec(&s).unwrap();
    let an = analyze(&net, &Options::default()).unwrap();
    assert_eq!(an.stats.tasks, 0);
    assert_eq!(
        an.unsafe_instances,
        vec![
            UnsafeInstance {
                instance: 1,
                corner: Corner::Initial
            },
            UnsafeInstance {
                instance: 1,
                corner: Corner::Target
            }
        ]
    );
}
