//! Golden case: the paper's Fig. 1 (four routers in an iBGP full mesh, R3 announces `d`,
//! migration to two route-reflector clusters) and its Table I.

use cursor_bdd::Bdd;
use cursor_core::bgp::{self, BgpEnv, BgpScratch, Rmg};
use cursor_core::igp::{connectivity, Graph, IgpOptions};
use cursor_core::sym::Ctx;
use cursor_core::{analyze, synthesize, Options};
use cursor_model::Network;
use cursor_rules::Lit;

fn fig1() -> Network {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../cursor-model/tests/fixtures/fig1.json"
    );
    Network::from_json(&std::fs::read_to_string(path).unwrap()).unwrap()
}

// Update ids in the fixture.
const RM14: u32 = 0;
const RM23: u32 = 1;
const RM34: u32 = 2;
const RR13: u32 = 3;
const RR24: u32 = 4;

#[test]
fn fig1_violations_and_levels() {
    let net = fig1();
    for (id, name) in [
        (RM14, "rm-R1-R4"),
        (RM23, "rm-R2-R3"),
        (RM34, "rm-R3-R4"),
        (RR13, "rr-R1-R3"),
        (RR24, "rr-R2-R4"),
    ] {
        assert_eq!(net.find_update(name), Some(id));
    }
    // Instances: reachability R1, R2, R3, R4 -> d.
    assert_eq!(net.properties.len(), 4);

    // The violation BDDs, compared as functions in the executor's manager.
    let conn = connectivity(&net);
    let sl = bgp::slice(&net, &conn).unwrap();
    assert_eq!(sl.classes.len(), 1);
    assert!(sl.classes[0].collapsed);
    let rmg = Rmg::new(&net).unwrap();
    let graph = Graph::from_network(&net);
    let env = BgpEnv {
        rmg: &rmg,
        graph: &graph,
        conn: &conn,
        reach: sl.reach,
        igp: IgpOptions::default(),
    };
    for collapsed in [true, false] {
        let mut class = sl.classes[0].clone();
        class.collapsed = collapsed;
        let mut ctx = Ctx::new(net.num_updates());
        let mut s = BgpScratch::new();
        s.begin_task(&env);
        bgp::run_class(&mut ctx, &env, &class, &mut s).unwrap();
        let viol: Vec<Bdd> = net
            .properties
            .iter()
            .map(|p| bgp::violation(&mut ctx, &env, &class, &mut s, p).unwrap())
            .collect();
        let v = |ctx: &mut Ctx, u: u32| ctx.lit(u, true);
        let n = |ctx: &mut Ctx, u: u32| ctx.lit(u, false);
        let cube =
            |ctx: &mut Ctx, lits: &[Bdd]| lits.iter().fold(Bdd::TRUE, |a, &b| ctx.mgr.and(a, b));
        // R1 and R3 are never violated.
        assert_eq!(viol[0], Bdd::FALSE);
        assert_eq!(viol[2], Bdd::FALSE);
        // Table I: R2 loses d exactly in rm-R2-R3 AND NOT rr-R1-R3.
        let lits = [v(&mut ctx, RM23), n(&mut ctx, RR13)];
        let r2 = cube(&mut ctx, &lits);
        assert_eq!(viol[1], r2);
        // R4: three primes.
        let lits = [v(&mut ctx, RM34), v(&mut ctx, RM14), n(&mut ctx, RR24)];
        let a = cube(&mut ctx, &lits);
        let lits = [v(&mut ctx, RM34), n(&mut ctx, RR13), n(&mut ctx, RR24)];
        let b = cube(&mut ctx, &lits);
        let lits = [v(&mut ctx, RM34), v(&mut ctx, RM23), n(&mut ctx, RR13)];
        let c = cube(&mut ctx, &lits);
        let ab = ctx.mgr.or(a, b);
        let r4 = ctx.mgr.or(ab, c);
        assert_eq!(viol[3], r4, "collapsed {collapsed}");
    }

    // Through the pipeline: raw clauses are the primes, normalization drops the R4 prime
    // subsumed by R2's clause, and the two reflector updates come first.
    let an = analyze(&net, &Options::default()).unwrap();
    assert!(an.unsafe_instances.is_empty());
    let raw: Vec<(Vec<Lit>, u32)> = an.clauses.iter().map(|(c, p)| (c.to_vec(), p)).collect();
    use Lit as L;
    assert_eq!(
        raw,
        vec![
            (vec![L::pos(RM23), L::neg(RR13)], 1),
            (vec![L::pos(RM14), L::pos(RM34), L::neg(RR24)], 3),
            (vec![L::pos(RM23), L::pos(RM34), L::neg(RR13)], 3),
            (vec![L::pos(RM34), L::neg(RR13), L::neg(RR24)], 3),
        ]
    );
    let out = synthesize(&net, &Options::default()).unwrap();
    assert_eq!(out.clauses.len(), 3);
    assert_eq!(out.levels, vec![vec![RR13, RR24], vec![RM14, RM23, RM34]]);
    assert_eq!(out.stats.bgp_classes, 1);
    assert_eq!(out.stats.bgp_collapsed_classes, 1);
}

/// Hot potato: two egress routers announce the same prefix with equal attributes, so the IGP
/// cost decides; a weight change moves R1's choice from E1 to E2, which breaks the waypoint
/// through E1 unless a higher local preference already pins E1. Worked out by hand.
#[test]
fn hot_potato_weight_change() {
    use cursor_model::spec::UpdateSpec;
    use cursor_model::spec::{Delta, Dst, ExternalSpec, LinkSpec, PropertySpec, SessionSpec};
    use cursor_model::Spec;
    // R1 - E1 (cost 1, `w`: 5), R1 - E2 (cost 3). Full mesh.
    let mut s = Spec::new(["R1", "E1", "E2"]);
    s.links.push(LinkSpec::new("R1", "E1", 1));
    s.links.push(LinkSpec::new("R1", "E2", 3));
    for (a, b) in [("R1", "E1"), ("R1", "E2"), ("E1", "E2")] {
        s.ibgp.push(SessionSpec::peer(a, b));
    }
    s.external.push(ExternalSpec::new("E1", "d"));
    s.external.push(ExternalSpec::new("E2", "d"));
    s.updates
        .push(UpdateSpec::new("w", vec![Delta::set_weight("R1", "E1", 5)]));
    // `lp` gives E1's route a higher local preference, which makes it win whatever the cost.
    s.updates.push(UpdateSpec::new(
        "lp",
        vec![Delta::set_external(
            ExternalSpec::new("E1", "d").local_pref(200),
        )],
    ));
    s.properties
        .push(PropertySpec::waypoint("R1", Dst::prefix("d"), "E1"));
    let net = Network::from_spec(&s).unwrap();
    let an = analyze(&net, &Options::default()).unwrap();
    assert!(an.unsafe_instances.is_empty());
    // R1 leaves through E2 (missing E1) exactly when `w` is applied and `lp` is not.
    let raw: Vec<(Vec<Lit>, u32)> = an.clauses.iter().map(|(c, p)| (c.to_vec(), p)).collect();
    assert_eq!(raw, vec![(vec![Lit::pos(0), Lit::neg(1)], 0)]);
    // Only best(R1) has a tier with two egress routers (E1 and E2 always use their own route),
    // and only that tier needs label DAGs, one per egress.
    assert_eq!(an.stats.bgp_cost_tiers, 1);
    assert_eq!(an.stats.bgp_igp_runs, 2);
    let out = synthesize(&net, &Options::default()).unwrap();
    assert_eq!(out.sequence, vec![1, 0]);
}
