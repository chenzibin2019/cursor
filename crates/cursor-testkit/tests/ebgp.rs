//! The eBGP executor against the protocol played out in every configuration (every assignment of
//! every random network, at most 9 updates), then `analyze` and `synthesize` on the same kind of
//! network: clause semantics, unsafe-instance reports, checked sequences, node budgets and
//! determinism across thread counts.

use cursor_core::ebgp::{self, EbgpScratch, Fabric};
use cursor_core::igp::{Graph, IgpOptions, LabelDag};
use cursor_core::sym::Ctx;
use cursor_core::{analyze, synthesize, Corner, Error, Options, UnsafeInstance};
use cursor_model::{Network, RouterId};
use cursor_rules::Lit;
use cursor_testkit::brute::{
    assignment, eval, keep_safe_at_corners, prefix_assignment, present, State,
};
use cursor_testkit::gen::{random_ebgp_network, EbgpGenConfig};
use cursor_testkit::path_vector::PathVector;
use cursor_testkit::Rng;

fn configs() -> [EbgpGenConfig; 3] {
    let d = EbgpGenConfig::default();
    [
        d,
        // Few ASes: most of what loop detection does.
        EbgpGenConfig { max_ases: 3, ..d },
        // Hardly any AS with two routers.
        EbgpGenConfig { max_ases: 40, ..d },
    ]
}

/// `net` with an AS of its own for every router: loop detection then changes nothing.
fn distinct_ases(net: &Network) -> Network {
    let mut net = net.clone();
    for (r, asn) in net.asns.iter_mut().enumerate() {
        *asn = Some(1 + r as u32);
    }
    net
}

/// Every label and every next hop of every router, in every state.
#[test]
fn executor_matches_the_protocol() {
    const INSTANCES: usize = 3000;
    let mut rng = Rng::new(0xeb_6901);
    let cfgs = configs();
    let mut s = EbgpScratch::new();
    let mut dag = LabelDag::new();
    let (mut classes, mut tables, mut dropped) = (0usize, 0usize, 0usize);
    for it in 0..INSTANCES {
        let net = random_ebgp_network(&mut rng, &cfgs[it % cfgs.len()]);
        if net.ebgp.is_empty() {
            continue;
        }
        let ecmp = it % 3 != 2;
        let nu = net.num_updates();
        let nr = net.num_routers();
        let fabric = Fabric::new(&net);
        let loop_free = distinct_ases(&net);
        let mut ctx = Ctx::new(nu);
        for class in &ebgp::slice(&net).unwrap() {
            ctx.reset();
            let opts = IgpOptions {
                ecmp,
                ..IgpOptions::default()
            };
            let all: Vec<RouterId> = (0..nr as RouterId).collect();
            // "Every router" said in both ways.
            let targets: &[RouterId] = if it % 2 == 0 { &[] } else { &all };
            ebgp::run(
                &mut ctx,
                &fabric,
                &class.origins,
                targets,
                &opts,
                &mut s,
                &mut dag,
            )
            .unwrap();
            classes += 1;
            for mask in 0..1u64 << nu {
                let a = assignment(nu, mask);
                let want = PathVector::new(&net, &a, class.prefixes[0], ecmp);
                let other = PathVector::new(&loop_free, &a, class.prefixes[0], ecmp);
                for r in 0..nr {
                    let routes = &want.tables[r];
                    let len = routes.first().map(|r| r.path.len());
                    dropped += usize::from(other.tables[r].first().map(|r| r.path.len()) != len);
                    let here: Vec<u32> = dag.by_node[r]
                        .iter()
                        .copied()
                        .filter(|&l| eval(&ctx, dag.labels[l as usize].guard, &a))
                        .collect();
                    assert_eq!(eval(&ctx, dag.settled[r], &a), !routes.is_empty());
                    let costs: Vec<u64> =
                        here.iter().map(|&l| dag.labels[l as usize].cost).collect();
                    let lens: Vec<u64> = len.into_iter().map(|l| l as u64).collect();
                    assert_eq!(costs, lens, "instance {it}, router {r}, {a:?}");
                    let hops: Vec<Option<RouterId>> = here
                        .iter()
                        .flat_map(|&l| dag.edges_of(l))
                        .filter(|e| eval(&ctx, e.guard, &a))
                        .map(|e| {
                            let next = dag.labels[e.next as usize].node;
                            if next == nr as u32 {
                                return None;
                            }
                            let f = &net.ebgp[e.link as usize];
                            assert!(present(f.presence, &a));
                            assert!(
                                (f.a, f.b) == (r as u32, next) || (f.b, f.a) == (r as u32, next)
                            );
                            Some(next)
                        })
                        .collect();
                    let from: Vec<Option<RouterId>> = routes.iter().map(|r| r.from).collect();
                    assert_eq!(hops, from, "instance {it}, router {r}, {a:?}");
                    tables += 1;
                }
            }
        }
    }
    eprintln!(
        "protocol: {INSTANCES} networks, {classes} classes, {tables} tables compared, {dropped} \
         of them different without loop detection"
    );
    assert!(tables > 1_000_000 && dropped > tables / 20);
}

/// What the converged network does depends on its configuration only, not on the one before.
#[test]
fn the_stable_state_does_not_depend_on_the_start() {
    let mut rng = Rng::new(0xeb_57a8);
    let cfgs = configs();
    let mut moves = 0;
    for it in 0..4000 {
        let net = random_ebgp_network(&mut rng, &cfgs[it % cfgs.len()]);
        let nu = net.num_updates();
        let ecmp = it % 2 == 0;
        for p in 0..net.num_prefixes() as u32 {
            let from = assignment(nu, rng.next_u64());
            let to = assignment(nu, rng.next_u64());
            let before = PathVector::new(&net, &from, p, ecmp);
            let after = PathVector::new(&net, &to, p, ecmp);
            moves += usize::from(before != after);
            assert_eq!(before.settle(&net, &to, p, ecmp), after, "instance {it}");
        }
    }
    assert!(moves > 3000, "{moves}");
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

fn clause_true(c: &[Lit], a: &[bool]) -> bool {
    c.iter().all(|l| a[l.update() as usize] == l.is_positive())
}

#[test]
fn analyze_matches_the_protocol() {
    const INSTANCES: usize = 3000;
    let mut rng = Rng::new(0xeb_a7a1);
    let cfgs = configs();
    let (mut safe, mut unsafe_count, mut checks, mut violations) = (0usize, 0, 0, 0);
    for it in 0..INSTANCES {
        let net = random_ebgp_network(&mut rng, &cfgs[it % cfgs.len()]);
        if net.ebgp.is_empty() {
            continue;
        }
        let ecmp = it % 3 != 2;
        let g = Graph::from_network(&net);
        let nu = net.num_updates();
        let an = analyze(&net, &opts(1 + it % 2, ecmp)).unwrap();
        // One task per class, and nothing else.
        assert_eq!(an.stats.ebgp_classes, an.stats.tasks as u64);
        assert_eq!((an.stats.labels, an.stats.bgp_classes), (0, 0));
        let states: Vec<(Vec<bool>, Vec<bool>)> = (0..1u64 << nu)
            .map(|mask| {
                let a = assignment(nu, mask);
                let mut st = State::new(&net, &g, &a, ecmp);
                let violated = net.properties.iter().map(|p| st.violated(p)).collect();
                (a, violated)
            })
            .collect();
        let mut expect_unsafe = Vec::new();
        for i in 0..net.properties.len() {
            for (state, corner) in [
                (&states[0], Corner::Initial),
                (&states[(1 << nu) - 1], Corner::Target),
            ] {
                if state.1[i] {
                    expect_unsafe.push(UnsafeInstance {
                        instance: i,
                        corner,
                    });
                }
            }
        }
        assert_eq!(an.unsafe_instances, expect_unsafe, "instance {it}");
        for (i, p) in net.properties.iter().enumerate() {
            if expect_unsafe.iter().any(|u| u.instance == i) {
                unsafe_count += 1;
                continue;
            }
            safe += 1;
            let clauses: Vec<&[Lit]> = an
                .clauses
                .iter()
                .filter(|&(_, prov)| prov == i as u32)
                .map(|(c, _)| c)
                .collect();
            for (a, violated) in &states {
                assert_eq!(
                    clauses.iter().any(|c| clause_true(c, a)),
                    violated[i],
                    "instance {it}: {} (ecmp {ecmp}) at {a:?}",
                    net.describe_property(p)
                );
                checks += 1;
                violations += usize::from(violated[i]);
            }
        }
    }
    eprintln!(
        "analyze: {safe} safe and {unsafe_count} unsafe property instances, {checks} checks, \
         {violations} violations"
    );
    assert!(violations > 10_000);
}

#[test]
fn synthesize_end_to_end() {
    const INSTANCES: usize = 6000;
    let mut rng = Rng::new(0xeb_5e90);
    let cfgs = configs().map(|c| EbgpGenConfig {
        max_properties: 16,
        ..c
    });
    let (mut ordered, mut cyclic, mut nontrivial) = (0usize, 0usize, 0usize);
    for it in 0..INSTANCES {
        let ecmp = it % 4 != 3;
        let net =
            keep_safe_at_corners(&random_ebgp_network(&mut rng, &cfgs[it % cfgs.len()]), ecmp);
        if net.ebgp.is_empty() {
            continue;
        }
        let nu = net.num_updates();
        match synthesize(&net, &opts(1, ecmp)) {
            Ok(out) => {
                let g = Graph::from_network(&net);
                for k in 0..=nu {
                    let a = prefix_assignment(nu, &out.sequence, k);
                    let mut st = State::new(&net, &g, &a, ecmp);
                    for p in &net.properties {
                        assert!(
                            !st.violated(p),
                            "instance {it}: {} violated after {k} updates of {:?}",
                            net.describe_property(p),
                            out.sequence
                        );
                    }
                }
                ordered += 1;
                nontrivial += usize::from(!out.clauses.is_empty());
            }
            Err(Error::NoStringentOrder { .. }) => cyclic += 1,
            Err(e) => panic!("instance {it}: {}", e.describe(&net)),
        }
    }
    eprintln!(
        "synthesize: {ordered} sequences checked ({nontrivial} with clauses), {cyclic} without a \
         stringent order"
    );
    assert!(nontrivial > INSTANCES / 10);
}

/// Neither the number of threads nor a node budget that still suffices changes the result, and a
/// budget that does not suffice fails in the same task.
#[test]
fn threads_and_budgets_do_not_change_the_result() {
    let mut rng = Rng::new(0xeb_7ead);
    // More routers and updates than can be enumerated: more nodes to collect.
    let cfg = EbgpGenConfig {
        min_routers: 8,
        max_routers: 14,
        max_ases: 9,
        max_updates: 30,
        max_properties: 12,
    };
    let (mut tight_ok, mut tight_failed, mut collections) = (0usize, 0usize, 0u64);
    for it in 0..400 {
        let net = random_ebgp_network(&mut rng, &cfg);
        if net.ebgp.is_empty() {
            continue;
        }
        let ecmp = it % 2 == 0;
        let a1 = analyze(&net, &opts(1, ecmp)).unwrap();
        let a4 = analyze(&net, &opts(4, ecmp)).unwrap();
        assert_eq!(a1.clauses, a4.clauses, "instance {it}");
        assert_eq!(a1.unsafe_instances, a4.unsafe_instances);
        assert_eq!(
            synthesize(&net, &opts(1, ecmp)).map(|o| (o.levels, o.clauses)),
            synthesize(&net, &opts(4, ecmp)).map(|o| (o.levels, o.clauses)),
        );
        let tight = |threads| Options {
            max_bdd_nodes: 8 + it,
            ..opts(threads, ecmp)
        };
        let t1 = analyze(&net, &tight(1));
        let t4 = analyze(&net, &tight(4));
        match (&t1, &t4) {
            (Ok(t1), Ok(t4)) => {
                assert_eq!(t1.clauses, a1.clauses, "instance {it}");
                assert_eq!(t4.clauses, a1.clauses, "instance {it}");
                tight_ok += 1;
                collections += t1.stats.budget_collections;
            }
            _ => {
                assert_eq!(t1.as_ref().err(), t4.as_ref().err(), "instance {it}");
                let Some(Error::TaskTooLarge { what, .. }) = t1.err() else {
                    panic!("instance {it}: another error");
                };
                assert!(what.starts_with("the eBGP task for prefix p"), "{what}");
                tight_failed += 1;
            }
        }
    }
    eprintln!("tight budgets: {tight_ok} ok ({collections} collections), {tight_failed} failed");
    assert!(tight_ok > 20 && tight_failed > 20 && collections > 0);
}
