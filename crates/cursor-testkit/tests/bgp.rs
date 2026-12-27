//! The BGP executor against the paper-literal reference (same handles) and against the brute
//! force (every assignment of every random instance, at most 10 updates), then `analyze` and
//! `synthesize` on BGP instances: clause semantics, unsafe-instance reports, checked sequences
//! and determinism across thread counts.

use cursor_bdd::Bdd;
use cursor_core::bgp::{self, best, dbest, BgpEnv, BgpScratch, BgpSlice, BgpStats, ReachMode, Rmg};
use cursor_core::igp::{connectivity, Connectivity, Graph, IgpOptions};
use cursor_core::sym::Ctx;
use cursor_core::{analyze, synthesize, Corner, Error, Options, Output, UnsafeInstance};
use cursor_model::{Network, Target};
use cursor_rules::Lit;
use cursor_testkit::bgp_reference;
use cursor_testkit::brute::{assignment, eval, keep_safe_at_corners, prefix_assignment, State};
use cursor_testkit::gen::{random_bgp_network, BgpGenConfig};
use cursor_testkit::Rng;

struct Setup {
    conn: Connectivity,
    graph: Graph,
    rmg: Rmg,
    slice: BgpSlice,
}

fn setup(net: &Network) -> Option<Setup> {
    let conn = connectivity(net);
    let slice = bgp::slice(net, &conn)?;
    Some(Setup {
        graph: Graph::from_network(net),
        rmg: Rmg::new(net).expect("generated client relations are acyclic"),
        conn,
        slice,
    })
}

impl Setup {
    fn env(&self, ecmp: bool) -> BgpEnv<'_> {
        BgpEnv {
            rmg: &self.rmg,
            graph: &self.graph,
            conn: &self.conn,
            reach: self.slice.reach,
            igp: IgpOptions {
                ecmp,
                max_nodes: usize::MAX,
                collect: false,
                ..IgpOptions::default()
            },
        }
    }
}

fn configs() -> [BgpGenConfig; 4] {
    let d = BgpGenConfig::default();
    [
        d,
        BgpGenConfig {
            existence_changes: false,
            ..d
        },
        BgpGenConfig {
            only_reachability: true,
            existence_changes: false,
            ..d
        },
        BgpGenConfig {
            only_reachability: true,
            max_weight: 2,
            ..d
        },
    ]
}

#[test]
fn executor_matches_pull_reference() {
    const INSTANCES: usize = 6000;
    let mut rng = Rng::new(0xb6_9001);
    let cfgs = configs();
    let mut s = BgpScratch::new();
    let (mut nodes, mut classes, mut collapsed) = (0usize, 0usize, 0usize);
    for it in 0..INSTANCES {
        let net = random_bgp_network(&mut rng, &cfgs[it % cfgs.len()]);
        let Some(su) = setup(&net) else { continue };
        let env = su.env(true);
        let mut ctx = Ctx::new(net.num_updates());
        for task in &su.slice.tasks {
            ctx.reset();
            s.begin_task(&env);
            for &c in &task.classes {
                let class = &su.slice.classes[c as usize];
                bgp::run_class(&mut ctx, &env, class, &mut s).unwrap();
                let want = bgp_reference::binode(&mut ctx, &su.rmg, &su.graph, class);
                for v in 0..su.rmg.num_nodes() as u32 {
                    if class.collapsed {
                        let mut dom = Bdd::FALSE;
                        for &(_, g) in &want[v as usize] {
                            dom = ctx.mgr.or(dom, g);
                        }
                        assert_eq!(
                            s.has_route(&mut ctx, v),
                            dom,
                            "instance {it}, class {c} (collapsed), node {v}"
                        );
                    } else {
                        assert_eq!(
                            s.result(v),
                            &want[v as usize][..],
                            "instance {it}, class {c}, node {v}\n{}",
                            net_summary(&net)
                        );
                    }
                    nodes += 1;
                }
                classes += 1;
                collapsed += usize::from(class.collapsed);
            }
        }
    }
    eprintln!(
        "pull reference: {INSTANCES} instances, {classes} classes ({collapsed} collapsed), {nodes} RMG nodes compared"
    );
    assert!(collapsed > 100 && classes - collapsed > 1000);
}

fn net_summary(net: &Network) -> String {
    format!(
        "{} routers, sessions {:?}, externals {:?}, updates {:?}",
        net.num_routers(),
        net.sessions,
        net.externals,
        net.updates
    )
}

/// Every assignment: the selection of every router against the concrete BiNode, and every
/// property instance's violation BDD against the concrete check.
#[test]
fn executor_matches_brute_force() {
    const INSTANCES: usize = 4000;
    let mut rng = Rng::new(0xb7_0bce);
    let cfgs = configs();
    let mut s = BgpScratch::new();
    let (mut pairs, mut props, mut nets) = (0usize, 0usize, 0usize);
    let mut work = BgpStats::default();
    let mut dynamic = 0usize;
    for it in 0..INSTANCES {
        let net = random_bgp_network(&mut rng, &cfgs[it % cfgs.len()]);
        let Some(su) = setup(&net) else { continue };
        nets += 1;
        dynamic += usize::from(su.slice.reach == ReachMode::Dynamic);
        let ecmp = it % 3 != 2;
        let env = su.env(ecmp);
        let nu = net.num_updates();
        let nr = net.num_routers() as u32;
        let mut ctx = Ctx::new(nu);
        for task in &su.slice.tasks {
            ctx.reset();
            s.begin_task(&env);
            for &c in &task.classes {
                let class = &su.slice.classes[c as usize];
                bgp::run_class(&mut ctx, &env, class, &mut s).unwrap();
                let viols: Vec<Bdd> = class
                    .instances
                    .iter()
                    .map(|&i| {
                        let p = net.properties[i as usize];
                        bgp::violation(&mut ctx, &env, class, &mut s, &p).unwrap()
                    })
                    .collect();
                for mask in 0..(1u64 << nu) {
                    let a = assignment(nu, mask);
                    let mut st = State::new(&net, &su.graph, &a, ecmp);
                    for &prefix in &class.prefixes {
                        let sel = st.selection(prefix).to_vec();
                        for r in 0..nr {
                            for v in [dbest(r), best(r)] {
                                let conc = sel[v as usize];
                                let mut got = None;
                                for &(route, g) in s.result(v) {
                                    if eval(&ctx, g, &a) {
                                        assert!(got.is_none(), "two routes hold at node {v}");
                                        got = Some(route);
                                    }
                                }
                                if class.collapsed {
                                    assert_eq!(
                                        got.is_some(),
                                        conc.is_some(),
                                        "instance {it}: has-route at node {v}, {a:?}"
                                    );
                                } else {
                                    let conc = conc.map(|f| {
                                        let e = &net.externals[f as usize];
                                        (e.router, e.attrs, e.presence)
                                    });
                                    let got = got.map(|route| {
                                        let r = &class.routes[route as usize];
                                        (r.egress, r.attrs, r.presence)
                                    });
                                    assert_eq!(
                                        got,
                                        conc,
                                        "instance {it}: node {v}, prefix {prefix}, {a:?}\n{}",
                                        net_summary(&net)
                                    );
                                }
                                pairs += 1;
                            }
                        }
                    }
                    for (k, &i) in class.instances.iter().enumerate() {
                        let p = net.properties[i as usize];
                        assert_eq!(
                            eval(&ctx, viols[k], &a),
                            st.violated(&p),
                            "instance {it}: {} (ecmp {ecmp}) at {a:?}\n{}",
                            net.describe_property(&p),
                            net_summary(&net)
                        );
                        props += 1;
                    }
                }
            }
            work.add(&s.stats);
        }
    }
    eprintln!(
        "BGP brute force: {nets} networks ({dynamic} with links added or removed), {pairs} (node, assignment) selections, {props} property checks; executor work {work:?}"
    );
    // The cross-check must exercise every path of the selection.
    assert!(dynamic > nets / 5);
    assert!(work.cost_tiers > 1000 && work.collapsed_classes > 100 && work.sweeps > 10_000);
}

fn clause_true(c: &[Lit], a: &[bool]) -> bool {
    c.iter().all(|l| a[l.update() as usize] == l.is_positive())
}

fn opts(threads: usize, ecmp: bool) -> Options {
    Options {
        threads,
        ecmp,
        // Random networks: cyclic stringent rules are counted, not handed to the exact search.
        fallback: false,
        ..Options::default()
    }
}

#[test]
fn analyze_matches_brute_force_bgp() {
    const INSTANCES: usize = 2000;
    let mut rng = Rng::new(0x0a7a_1b69);
    let cfgs = configs();
    let (mut safe, mut unsafe_count, mut checks) = (0usize, 0usize, 0usize);
    for it in 0..INSTANCES {
        let net = random_bgp_network(&mut rng, &cfgs[it % cfgs.len()]);
        let ecmp = it % 3 != 2;
        let g = Graph::from_network(&net);
        let nu = net.num_updates();
        let an = analyze(&net, &opts(1 + it % 2, ecmp)).unwrap();
        let mut lo = State::new(&net, &g, &vec![false; nu], ecmp);
        let mut hi = State::new(&net, &g, &vec![true; nu], ecmp);
        let mut expect_unsafe = Vec::new();
        for (i, p) in net.properties.iter().enumerate() {
            if lo.violated(p) {
                expect_unsafe.push(UnsafeInstance {
                    instance: i,
                    corner: Corner::Initial,
                });
            }
            if hi.violated(p) {
                expect_unsafe.push(UnsafeInstance {
                    instance: i,
                    corner: Corner::Target,
                });
            }
        }
        assert_eq!(an.unsafe_instances, expect_unsafe, "instance {it}");
        let provs: Vec<u32> = (0..an.clauses.len())
            .map(|c| an.clauses.provenance(c))
            .collect();
        assert!(provs.windows(2).all(|w| w[0] <= w[1]));
        let states: Vec<Vec<bool>> = (0..(1u64 << nu)).map(|m| assignment(nu, m)).collect();
        let mut concrete: Vec<State> = states
            .iter()
            .map(|a| State::new(&net, &g, a, ecmp))
            .collect();
        for (i, p) in net.properties.iter().enumerate() {
            if expect_unsafe.iter().any(|u| u.instance == i) {
                unsafe_count += 1;
                assert!(!provs.contains(&(i as u32)), "unsafe instance with clauses");
                continue;
            }
            safe += 1;
            for (a, st) in states.iter().zip(concrete.iter_mut()) {
                let by_clause = (0..an.clauses.len()).any(|c| {
                    an.clauses.provenance(c) == i as u32 && clause_true(an.clauses.clause(c), a)
                });
                assert_eq!(
                    by_clause,
                    st.violated(p),
                    "instance {it}: {} (ecmp {ecmp}) at {a:?}",
                    net.describe_property(p)
                );
                checks += 1;
            }
        }
    }
    eprintln!(
        "analyze (BGP): {INSTANCES} networks, {safe} safe and {unsafe_count} unsafe property instances, {checks} assignment checks"
    );
}

/// Walks the sequence and checks every property concretely at every prefix.
fn check_output(net: &Network, out: &Output, ecmp: bool) {
    let g = Graph::from_network(net);
    let nu = net.num_updates();
    let mut sorted = out.sequence.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, (0..nu as u32).collect::<Vec<_>>());
    for k in 0..=nu {
        let a = prefix_assignment(nu, &out.sequence, k);
        let mut st = State::new(net, &g, &a, ecmp);
        for p in &net.properties {
            assert!(
                !st.violated(p),
                "{} violated after {k} updates of {:?}",
                net.describe_property(p),
                out.sequence
            );
        }
    }
}

#[test]
fn synthesize_end_to_end_bgp() {
    const INSTANCES: usize = 6000;
    let mut rng = Rng::new(0x5e9_b69);
    let cfgs = configs().map(|c| BgpGenConfig {
        max_properties: 14,
        ..c
    });
    let (mut ok, mut cyclic, mut nontrivial) = (0usize, 0usize, 0usize);
    for it in 0..INSTANCES {
        let ecmp = it % 4 != 3;
        let net = keep_safe_at_corners(&random_bgp_network(&mut rng, &cfgs[it % 4]), ecmp);
        match synthesize(&net, &opts(1, ecmp)) {
            Ok(out) => {
                check_output(&net, &out, ecmp);
                ok += 1;
                if !out.clauses.is_empty() {
                    nontrivial += 1;
                }
            }
            Err(Error::NoStringentOrder { .. }) => cyclic += 1,
            Err(e) => panic!("instance {it}: {}", e.describe(&net)),
        }
    }
    eprintln!(
        "synthesize (BGP): {INSTANCES} networks, {ok} sequences checked ({nontrivial} with clauses), {cyclic} without a stringent order"
    );
    assert!(
        nontrivial > INSTANCES / 10,
        "too few instances exercise the rules"
    );
}

#[test]
fn output_does_not_depend_on_thread_count_bgp() {
    const INSTANCES: usize = 400;
    let mut rng = Rng::new(0x7_b69);
    let cfgs = configs();
    for it in 0..INSTANCES {
        let net = random_bgp_network(&mut rng, &cfgs[it % cfgs.len()]);
        let ecmp = it % 2 == 0;
        let a1 = analyze(&net, &opts(1, ecmp)).unwrap();
        let a4 = analyze(&net, &opts(4, ecmp)).unwrap();
        assert_eq!(a1.clauses, a4.clauses, "instance {it}");
        assert_eq!(a1.unsafe_instances, a4.unsafe_instances);
        let safe = keep_safe_at_corners(&net, ecmp);
        match (
            synthesize(&safe, &opts(1, ecmp)),
            synthesize(&safe, &opts(4, ecmp)),
        ) {
            (Ok(o1), Ok(o4)) => {
                assert_eq!(o1.levels, o4.levels);
                assert_eq!(o1.sequence, o4.sequence);
                assert_eq!(o1.clauses, o4.clauses);
            }
            (Err(e1), Err(e4)) => assert_eq!(e1, e4),
            (r1, r4) => panic!("instance {it}: {:?} vs {:?}", r1.is_ok(), r4.is_ok()),
        }
        let tight = |threads| Options {
            max_bdd_nodes: 2 + it % 40,
            ..opts(threads, ecmp)
        };
        assert_eq!(
            analyze(&net, &tight(1)).err(),
            analyze(&net, &tight(4)).err(),
            "instance {it}"
        );
    }
}

/// A prefix that some router can never reach is reported at both corners; the task naming in
/// `TaskTooLarge` and the RMG cycle error.
#[test]
fn bgp_error_cases() {
    use cursor_model::spec::UpdateSpec;
    use cursor_model::spec::{Delta, Dst, ExternalSpec, LinkSpec, PropertySpec, SessionSpec};
    use cursor_model::{SessionKind, Spec};

    // R3 has no session: it never learns d.
    let mut spec = Spec::new(["R1", "R2", "R3"]);
    spec.links.push(LinkSpec::new("R1", "R2", 1));
    spec.links.push(LinkSpec::new("R2", "R3", 1));
    spec.ibgp.push(SessionSpec::peer("R1", "R2"));
    spec.external.push(ExternalSpec::new("R1", "d"));
    spec.properties
        .push(PropertySpec::reachability("*", Dst::prefix("d")));
    let net = Network::from_spec(&spec).unwrap();
    let an = analyze(&net, &Options::default()).unwrap();
    assert_eq!(
        an.unsafe_instances,
        vec![
            UnsafeInstance {
                instance: 2,
                corner: Corner::Initial
            },
            UnsafeInstance {
                instance: 2,
                corner: Corner::Target
            }
        ]
    );
    assert_eq!(an.stats.bgp_classes, 1);
    assert_eq!(an.stats.bgp_collapsed_classes, 1);
    assert_eq!(an.stats.rmg_nodes, 6);
    assert_eq!(an.stats.bgp_igp_runs, 0);
    assert!(net
        .properties
        .iter()
        .all(|p| matches!(p.dst, Target::Prefix(_))));

    // A node budget of 1 fails in the BGP task, which is named by its prefix.
    let tiny = Options {
        max_bdd_nodes: 1,
        ..Options::default()
    };
    let mut s2 = spec.clone();
    s2.updates.push(UpdateSpec::new(
        "rm",
        vec![Delta::remove_session("R1", "R2")],
    ));
    let net2 = Network::from_spec(&s2).unwrap();
    match analyze(&net2, &tiny) {
        Err(Error::TaskTooLarge { what, limit: 1 }) => {
            assert!(what.contains("prefix d"), "{what}")
        }
        other => panic!("expected TaskTooLarge, got {other:?}"),
    }

    // Client relations that form a cycle across the two configurations.
    let mut s3 = spec.clone();
    s3.ibgp[0] = SessionSpec::client("R1", "R2");
    s3.updates.push(UpdateSpec::new(
        "flip",
        vec![Delta::set_session("R2", "R1", SessionKind::Client)],
    ));
    let net3 = Network::from_spec(&s3).unwrap();
    let err = analyze(&net3, &Options::default()).unwrap_err();
    assert_eq!(
        err,
        Error::RmgCycle {
            routers: vec![0, 1]
        }
    );
    assert!(err.describe(&net3).to_string().contains("R1, R2"));
}
