//! Garbage collection inside a run (`IgpOptions::max_nodes` below what the run creates): the
//! label DAG equals that of a run without a budget, guard by guard at every assignment.

use cursor_core::igp::{run, Graph, IgpOptions, IgpScratch, LabelDag};
use cursor_core::sym::Ctx;
use cursor_testkit::brute::{assignment, eval};
use cursor_testkit::gen::{random_network, GenConfig};
use cursor_testkit::Rng;

const INSTANCES: usize = 600;

#[test]
fn collection_during_a_run_keeps_the_results() {
    let mut rng = Rng::new(0x9c_0001);
    let cfg = GenConfig {
        min_routers: 5,
        ..GenConfig::default()
    };
    let (mut collected, mut compared) = (0u64, 0usize);
    for it in 0..INSTANCES {
        let net = random_network(&mut rng, &cfg);
        let g = Graph::from_network(&net);
        let nu = net.num_updates();
        let dest = rng.index(g.num_nodes()) as u32;
        let ecmp = it % 2 == 0;
        let mut a = Ctx::new(nu);
        let mut full = LabelDag::new();
        let mut scratch = IgpScratch::new();
        let free = IgpOptions {
            ecmp,
            max_nodes: usize::MAX,
            collect: false,
            ..IgpOptions::default()
        };
        run(&mut a, &g, dest, &[], &free, &mut scratch, &mut full).unwrap();
        let made = a.mgr.num_nodes();
        if made < 40 {
            continue;
        }
        // A budget below what the run creates: it collects, and either fails or finishes.
        let mut b = Ctx::new(nu);
        let mut dag = LabelDag::new();
        let tight = IgpOptions {
            ecmp,
            max_nodes: made * 3 / 4,
            collect: true,
            ..IgpOptions::default()
        };
        let gcs = b.mgr.stats().gcs;
        if run(&mut b, &g, dest, &[], &tight, &mut scratch, &mut dag).is_err() {
            continue;
        }
        collected += b.mgr.stats().gcs - gcs;
        assert_eq!(dag.labels.len(), full.labels.len(), "instance {it}");
        assert_eq!(dag.edges.len(), full.edges.len(), "instance {it}");
        for mask in 0..(1u64 << nu) {
            let x = assignment(nu, mask);
            for (l, m) in dag.labels.iter().zip(&full.labels) {
                assert_eq!((l.node, l.cost, &l.edges), (m.node, m.cost, &m.edges));
                assert_eq!(
                    eval(&b, l.guard, &x),
                    eval(&a, m.guard, &x),
                    "instance {it}"
                );
            }
            for (e, f) in dag.edges.iter().zip(&full.edges) {
                assert_eq!((e.link, e.next), (f.link, f.next));
                assert_eq!(
                    eval(&b, e.guard, &x),
                    eval(&a, f.guard, &x),
                    "instance {it}"
                );
            }
            for (s, t) in dag.settled.iter().zip(&full.settled) {
                assert_eq!(eval(&b, *s, &x), eval(&a, *t, &x), "instance {it}");
            }
        }
        compared += 1;
    }
    eprintln!("igp gc: {compared} runs compared, {collected} collections");
    assert!(collected > 0 && compared > 0);
}
