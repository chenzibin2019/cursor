//! The lazy pipeline of `synthesize` (`Options::skip_covered`), the label DAGs that properties
//! build with their sources as targets, and the node budget after a finished instance.
//!
//! The brute force enumerates configuration states; it runs only on instances of at most 10
//! updates (design.md, ground rule 1).

use cursor_bdd::Bdd;
use cursor_core::bgp::{self, BgpEnv, BgpScratch, Rmg};
use cursor_core::igp::{connectivity, Graph, IgpOptions};
use cursor_core::sym::Ctx;
use cursor_core::{analyze, analyze_for_synthesis, synthesize, Error, Options, Output, Stats};
use cursor_model::{Network, PropertyKind, Target};
use cursor_rules::{ClauseDb, Lit};
use cursor_testkit::brute::{assignment, keep_safe_at_corners, prefix_assignment, State};
use cursor_testkit::gen::{random_bgp_network, random_network, BgpGenConfig, GenConfig};
use cursor_testkit::Rng;

fn clause_true(c: &[Lit], a: &[bool]) -> bool {
    c.iter().all(|l| a[l.update() as usize] == l.is_positive())
}

fn any_true(db: &ClauseDb, a: &[bool]) -> bool {
    db.iter().any(|(c, _)| clause_true(c, a))
}

fn opts(threads: usize, ecmp: bool, skip_covered: bool) -> Options {
    Options {
        threads,
        ecmp,
        skip_covered,
        // Random networks: cyclic stringent rules are counted, not handed to the exact search.
        fallback: false,
        ..Options::default()
    }
}

/// Configurations that mix session, route, weight and link updates with waypoint,
/// reachability and multi-path instances towards prefixes and routers, with the
/// preferred-egress structure that produces covered and uncovered deferred instances.
fn configs() -> [BgpGenConfig; 3] {
    let d = BgpGenConfig {
        primary: true,
        ..BgpGenConfig::default()
    };
    [
        d,
        BgpGenConfig {
            existence_changes: false,
            ..d
        },
        BgpGenConfig {
            max_weight: 2,
            max_properties: 12,
            ..d
        },
    ]
}

/// Waypoint instances towards prefixes.
fn prefix_waypoints(net: &Network) -> usize {
    net.properties
        .iter()
        .filter(|p| {
            matches!(p.kind, PropertyKind::Waypoint { .. }) && matches!(p.dst, Target::Prefix(_))
        })
        .count()
}

/// Walks the sequence and checks every property concretely at every prefix.
fn check_output(net: &Network, g: &Graph, out: &Output, ecmp: bool) {
    let nu = net.num_updates();
    let mut sorted = out.sequence.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, (0..nu as u32).collect::<Vec<_>>());
    for k in 0..=nu {
        let a = prefix_assignment(nu, &out.sequence, k);
        let mut st = State::new(net, g, &a, ecmp);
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

#[derive(Default, Debug)]
struct Counts {
    networks: usize,
    unsafe_networks: usize,
    with_deferred: usize,
    with_covered: usize,
    with_uncovered: usize,
    deferred: usize,
    covered: usize,
    not_deferred_waypoints: usize,
    sequences: usize,
    cyclic_on: usize,
    cyclic_off: usize,
    /// Cyclic without skipping, a sequence with it.
    rescued: usize,
    /// A sequence without skipping, cyclic with it.
    lost: usize,
    state_checks: usize,
}

impl Counts {
    fn add_stats(&mut self, net: &Network, s: &Stats) {
        self.deferred += s.deferred_instances;
        self.covered += s.covered_instances;
        self.not_deferred_waypoints += prefix_waypoints(net) - s.deferred_instances;
        self.with_deferred += usize::from(s.deferred_instances > 0);
        self.with_covered += usize::from(s.covered_instances > 0);
        self.with_uncovered += usize::from(s.deferred_instances > s.covered_instances);
    }
}

/// `synthesize` with skipping on and off: the same unsafe instances; the clauses the lazy
/// pipeline keeps are true in exactly the states in which some instance is violated (brute
/// force over all `2^n` states); every sequence passes the concrete check at each prefix.
#[test]
fn skipping_covered_instances_is_sound() {
    const INSTANCES: usize = 6000;
    let mut rng = Rng::new(0x1a2e_0001);
    let cfgs = configs();
    let mut n = Counts::default();
    for it in 0..INSTANCES {
        let ecmp = it % 3 != 2;
        let net = random_bgp_network(&mut rng, &cfgs[it % cfgs.len()]);
        // Mostly networks that are safe at both ends; the others check the unsafe reports.
        let net = if it % 4 == 0 {
            net
        } else {
            keep_safe_at_corners(&net, ecmp)
        };
        let g = Graph::from_network(&net);
        let nu = net.num_updates();
        n.networks += 1;
        let lazy = analyze_for_synthesis(&net, &opts(1, ecmp, true)).unwrap();
        let exact = analyze(&net, &opts(1, ecmp, true)).unwrap();
        assert_eq!(
            lazy.unsafe_instances, exact.unsafe_instances,
            "instance {it}"
        );
        assert_eq!(exact.stats.deferred_instances, 0);
        n.add_stats(&net, &lazy.stats);
        let on = synthesize(&net, &opts(1, ecmp, true));
        let off = synthesize(&net, &opts(1, ecmp, false));
        match (&on, &off) {
            (Err(Error::Unsafe { instances: a }), Err(Error::Unsafe { instances: b })) => {
                assert_eq!(a, b, "instance {it}");
                assert_eq!(a, &lazy.unsafe_instances);
                n.unsafe_networks += 1;
                continue;
            }
            (Err(Error::Unsafe { .. }), _) | (_, Err(Error::Unsafe { .. })) => {
                panic!("instance {it}: only one of the runs is unsafe: {on:?} / {off:?}")
            }
            _ => {}
        }
        assert!(lazy.unsafe_instances.is_empty());
        // The clauses of the lazy pipeline, before and after normalization, against the
        // violations of every instance.
        let mut sts: Vec<State> = (0..1u64 << nu)
            .map(|m| State::new(&net, &g, &assignment(nu, m), ecmp))
            .collect();
        for (m, st) in sts.iter_mut().enumerate() {
            let a = assignment(nu, m as u64);
            let violated = net.properties.iter().any(|p| st.violated(p));
            assert_eq!(
                any_true(&lazy.clauses, &a),
                violated,
                "instance {it} at {a:?}"
            );
            if let Ok(out) = &on {
                assert_eq!(
                    any_true(&out.clauses, &a),
                    violated,
                    "instance {it} at {a:?}"
                );
            }
            n.state_checks += 1;
        }
        for (r, cyc) in [(&on, &mut n.cyclic_on), (&off, &mut n.cyclic_off)] {
            match r {
                Ok(out) => {
                    check_output(&net, &g, out, ecmp);
                    n.sequences += 1;
                }
                Err(Error::NoStringentOrder { .. }) => *cyc += 1,
                Err(e) => panic!("instance {it}: {}", e.describe(&net)),
            }
        }
        n.rescued += usize::from(on.is_ok() && off.is_err());
        n.lost += usize::from(on.is_err() && off.is_ok());
    }
    eprintln!("lazy synthesis: {n:?}");
    // The feature must stay exercised: covered instances, deferred instances computed in the
    // second round, and waypoint instances towards prefixes that are not deferred.
    assert!(n.covered > 50, "{n:?}");
    assert!(n.deferred - n.covered > 500, "{n:?}");
    assert!(n.not_deferred_waypoints > 500, "{n:?}");
}

/// Everything but `stats` is the same for 1 and 4 threads with skipping on, on networks with
/// deferred instances (covered ones, uncovered ones, or both); so are errors under tight node
/// budgets.
#[test]
fn lazy_output_does_not_depend_on_thread_count() {
    const INSTANCES: usize = 3000;
    let mut rng = Rng::new(0x1a2e_0002);
    let cfgs = configs();
    let (mut with_covered, mut with_uncovered, mut compared) = (0usize, 0usize, 0usize);
    for it in 0..INSTANCES {
        let ecmp = it % 2 == 0;
        let net = random_bgp_network(&mut rng, &cfgs[it % cfgs.len()]);
        let net = if it % 4 == 0 {
            net
        } else {
            keep_safe_at_corners(&net, ecmp)
        };
        let a1 = analyze_for_synthesis(&net, &opts(1, ecmp, true)).unwrap();
        let s = a1.stats;
        if s.deferred_instances == 0 {
            continue;
        }
        with_covered += usize::from(s.covered_instances > 0);
        with_uncovered += usize::from(s.deferred_instances > s.covered_instances);
        let a4 = analyze_for_synthesis(&net, &opts(4, ecmp, true)).unwrap();
        assert_eq!(a1.clauses, a4.clauses, "instance {it}");
        assert_eq!(a1.unsafe_instances, a4.unsafe_instances, "instance {it}");
        assert_eq!(
            (a1.stats.deferred_instances, a1.stats.covered_instances),
            (a4.stats.deferred_instances, a4.stats.covered_instances)
        );
        let o1 = synthesize(&net, &opts(1, ecmp, true));
        let o4 = synthesize(&net, &opts(4, ecmp, true));
        match (o1, o4) {
            (Ok(x), Ok(y)) => {
                assert_eq!(
                    (x.levels, x.sequence, x.clauses),
                    (y.levels, y.sequence, y.clauses),
                    "instance {it}"
                );
            }
            (Err(x), Err(y)) => assert_eq!(x, y, "instance {it}"),
            (x, y) => panic!("instance {it}: {:?} vs {:?}", x.is_ok(), y.is_ok()),
        }
        for budget in [2 + it % 40, 50 + it % 400] {
            let tight = |threads| Options {
                max_bdd_nodes: budget,
                ..opts(threads, ecmp, true)
            };
            assert_eq!(
                analyze_for_synthesis(&net, &tight(1)).err(),
                analyze_for_synthesis(&net, &tight(4)).err(),
                "instance {it}, budget {budget}"
            );
        }
        compared += 1;
    }
    eprintln!(
        "lazy determinism: {compared} networks with deferred instances compared, {with_covered} with covered ones, {with_uncovered} with uncovered ones"
    );
    assert!(with_covered > 20 && with_uncovered > 200);
}

/// The violation of every waypoint and multi-path instance towards a prefix is the same BDD
/// (one manager) whether the properties read label DAGs over every router or DAGs run with
/// their sources as targets.
#[test]
fn targeted_label_dags_give_the_same_violations() {
    const INSTANCES: usize = 2500;
    let mut rng = Rng::new(0x7a29_e7ed);
    let base = BgpGenConfig {
        primary: true,
        ..BgpGenConfig::default()
    };
    let cfgs = [
        base,
        // Larger networks with more updates: no brute force here, and the corridor matters.
        BgpGenConfig {
            min_routers: 8,
            max_routers: 16,
            max_updates: 20,
            max_properties: 16,
            max_weight: 6,
            ..base
        },
        BgpGenConfig {
            min_routers: 8,
            max_routers: 16,
            max_updates: 20,
            max_properties: 16,
            existence_changes: false,
            ..base
        },
    ];
    let (mut viols, mut targeted, mut nets) = (0usize, 0u64, 0usize);
    let (mut full_scratch, mut tgt_scratch) = (BgpScratch::new(), BgpScratch::new());
    for it in 0..INSTANCES {
        let net = random_bgp_network(&mut rng, &cfgs[it % cfgs.len()]);
        let conn = connectivity(&net);
        let Some(sl) = bgp::slice(&net, &conn) else {
            continue;
        };
        nets += 1;
        let graph = Graph::from_network(&net);
        let rmg = Rmg::new(&net).expect("generated client relations are acyclic");
        let env = BgpEnv {
            rmg: &rmg,
            graph: &graph,
            conn: &conn,
            reach: sl.reach,
            igp: IgpOptions {
                ecmp: it % 3 != 2,
                max_nodes: usize::MAX,
                collect: false,
                ..IgpOptions::default()
            },
        };
        let mut ctx = Ctx::new(net.num_updates());
        for task in &sl.tasks {
            ctx.reset();
            let mut sources: Vec<u32> = task
                .instances
                .iter()
                .map(|&i| net.properties[i as usize])
                .filter(|p| !matches!(p.kind, PropertyKind::Reachability))
                .map(|p| p.src)
                .collect();
            sources.sort_unstable();
            sources.dedup();
            full_scratch.begin_task(&env);
            tgt_scratch.begin_task(&env);
            tgt_scratch.set_property_targets(&sources);
            for &c in &task.classes {
                let class = &sl.classes[c as usize];
                let props: Vec<_> = class
                    .instances
                    .iter()
                    .map(|&i| net.properties[i as usize])
                    .filter(|p| !matches!(p.kind, PropertyKind::Reachability))
                    .collect();
                if props.is_empty() {
                    continue;
                }
                // Both in one manager: equal functions are equal handles.
                bgp::run_class(&mut ctx, &env, class, &mut full_scratch).unwrap();
                let want: Vec<Bdd> = props
                    .iter()
                    .map(|p| bgp::violation(&mut ctx, &env, class, &mut full_scratch, p).unwrap())
                    .collect();
                bgp::run_class(&mut ctx, &env, class, &mut tgt_scratch).unwrap();
                for (p, w) in props.iter().zip(&want) {
                    let got = bgp::violation(&mut ctx, &env, class, &mut tgt_scratch, p).unwrap();
                    assert_eq!(
                        got,
                        *w,
                        "instance {it}: {} (ecmp {})",
                        net.describe_property(p),
                        env.igp.ecmp
                    );
                    viols += 1;
                }
            }
            targeted += tgt_scratch.stats.targeted_runs;
        }
    }
    eprintln!(
        "targeted DAGs: {nets} networks, {viols} violations compared, {targeted} targeted runs"
    );
    assert!(
        targeted > 1000 && viols > 3000,
        "{targeted} runs, {viols} violations"
    );
}

/// A BGP task whose propagation stays within the budget but whose property phase (violations,
/// without any IGP run; cover extraction has its own manager) passes it now fails with
/// `TaskTooLarge`, for 1 and 4 threads alike; with the budget at the task's final size it
/// succeeds.
#[test]
fn node_budget_holds_after_the_run_bgp() {
    const INSTANCES: usize = 6000;
    let mut rng = Rng::new(0xb0d6_e700);
    let cfg = BgpGenConfig {
        internal_properties: false,
        ..BgpGenConfig::default()
    };
    let mut found = 0usize;
    for it in 0..INSTANCES {
        let net = random_bgp_network(&mut rng, &cfg);
        let conn = connectivity(&net);
        let Some(sl) = bgp::slice(&net, &conn) else {
            continue;
        };
        if sl.tasks.len() != 1 || sl.tasks[0].classes.len() != 1 {
            continue;
        }
        let ecmp = it % 2 == 0;
        let graph = Graph::from_network(&net);
        let rmg = Rmg::new(&net).expect("acyclic");
        let env = BgpEnv {
            rmg: &rmg,
            graph: &graph,
            conn: &conn,
            reach: sl.reach,
            igp: IgpOptions {
                ecmp,
                max_nodes: usize::MAX,
                collect: false,
                ..IgpOptions::default()
            },
        };
        // The task as the pipeline runs it, measured: nodes after the propagation, IGP runs,
        // nodes after the last finished instance.
        let mut ctx = Ctx::new(net.num_updates());
        let mut s = BgpScratch::new();
        s.begin_task(&env);
        let mut sources: Vec<u32> = sl.tasks[0]
            .instances
            .iter()
            .map(|&i| net.properties[i as usize])
            .filter(|p| !matches!(p.kind, PropertyKind::Reachability))
            .map(|p| p.src)
            .collect();
        sources.sort_unstable();
        s.set_property_targets(&sources);
        let class = &sl.classes[sl.tasks[0].classes[0] as usize];
        bgp::run_class(&mut ctx, &env, class, &mut s).unwrap();
        let after_run = ctx.mgr.num_nodes();
        let runs = s.stats.igp_runs;
        let mut db = ClauseDb::new();
        for &i in &class.instances {
            let p = net.properties[i as usize];
            let v = bgp::violation(&mut ctx, &env, class, &mut s, &p).unwrap();
            if !ctx.mgr.eval_uniform(v, false) && !ctx.mgr.eval_uniform(v, true) {
                ctx.emit_clauses(v, i, usize::MAX, &mut db).unwrap();
            }
        }
        let at_end = ctx.mgr.num_nodes();
        if s.stats.igp_runs != runs || at_end <= after_run {
            continue;
        }
        let budget = |b, threads| Options {
            max_bdd_nodes: b,
            ..opts(threads, ecmp, false)
        };
        for threads in [1, 4] {
            match analyze(&net, &budget(after_run, threads)) {
                Err(Error::TaskTooLarge { what, limit }) => {
                    assert_eq!(limit, after_run);
                    assert!(what.contains("BGP task"), "{what}");
                }
                other => panic!("instance {it}: expected TaskTooLarge, got {other:?}"),
            }
            assert!(
                analyze(&net, &budget(at_end, threads)).is_ok(),
                "instance {it}"
            );
        }
        found += 1;
    }
    eprintln!("budget after the run (BGP): {found} networks");
    assert!(found > 50, "{found}");
}

/// Connectivity and IGP tasks collect garbage after an instance when they are over budget:
/// under budgets between the largest live size and the size a run reaches, the collection
/// after an instance lets tasks finish with the clauses of an unlimited run; errors under such
/// budgets are the same for 1 and 4 threads.
#[test]
fn collection_after_an_instance_rescues_igp_tasks() {
    const INSTANCES: usize = 1500;
    let mut rng = Rng::new(0x9c_0a17);
    let cfg = GenConfig {
        min_routers: 5,
        max_properties: 10,
        ..GenConfig::default()
    };
    let (mut rescued, mut failed) = (0usize, 0usize);
    for it in 0..INSTANCES {
        let net = random_network(&mut rng, &cfg);
        let ecmp = it % 2 == 0;
        let free = analyze(&net, &opts(1, ecmp, false)).unwrap();
        let peak = free.stats.peak_nodes;
        if peak < 40 {
            continue;
        }
        for b in [peak * 3 / 4, peak / 2, peak / 3] {
            let o = |threads| Options {
                max_bdd_nodes: b,
                ..opts(threads, ecmp, false)
            };
            let r1 = analyze(&net, &o(1));
            let r4 = analyze(&net, &o(4));
            match (&r1, &r4) {
                (Ok(a1), Ok(a4)) => {
                    assert_eq!(a1.clauses, free.clauses, "instance {it}, budget {b}");
                    assert_eq!(a1.unsafe_instances, free.unsafe_instances);
                    assert_eq!(a1.clauses, a4.clauses);
                    if a1.stats.budget_collections > 0 {
                        rescued += 1;
                    }
                }
                (Err(e1), Err(e4)) => {
                    assert_eq!(e1, e4, "instance {it}, budget {b}");
                    assert!(matches!(e1, Error::TaskTooLarge { .. }), "{e1:?}");
                    failed += 1;
                }
                _ => panic!("instance {it}, budget {b}: {r1:?} vs {r4:?}"),
            }
        }
    }
    eprintln!("budget after an instance (IGP): {rescued} runs finished after a collection, {failed} failed");
    assert!(rescued > 20, "{rescued}");
}
