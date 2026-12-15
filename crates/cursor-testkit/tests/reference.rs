//! The symbolic Dijkstra against the paper-literal Alg. 1 to 3, in one context: for every
//! router, the map cost -> guard must be the same handles.

use cursor_core::igp::{run, Graph, IgpOptions, IgpScratch, LabelDag};
use cursor_core::sym::Ctx;
use cursor_testkit::gen::{random_network, GenConfig};
use cursor_testkit::reference::{bellman_ford, dag_costs, route_costs};
use cursor_testkit::Rng;

const INSTANCES: usize = 2000;

#[test]
fn executor_matches_alg3() {
    let mut rng = Rng::new(0x5eed_0001);
    let cfgs = [
        GenConfig::default(),
        GenConfig {
            existence_changes: false,
            ..GenConfig::default()
        },
        GenConfig {
            max_weight: 3,
            ..GenConfig::default()
        },
    ];
    let mut scratch = IgpScratch::new();
    let mut dag = LabelDag::new();
    let mut compared = 0usize;
    for it in 0..INSTANCES {
        let cfg = &cfgs[it % cfgs.len()];
        let net = random_network(&mut rng, cfg);
        let g = Graph::from_network(&net);
        let n = g.num_nodes() as u32;
        let mut ctx = Ctx::new(net.num_updates());
        for dest in 0..n {
            for ecmp in [true, false] {
                ctx.reset();
                let opts = IgpOptions {
                    ecmp,
                    max_nodes: usize::MAX,
                    collect: false,
                    ..IgpOptions::default()
                };
                run(&mut ctx, &g, dest, &[], &opts, &mut scratch, &mut dag).unwrap();
                let routes = bellman_ford(&mut ctx, &g, dest);
                for r in 0..n {
                    let want = route_costs(&mut ctx, &routes[r as usize]);
                    let got = dag_costs(&mut ctx, &dag, r);
                    assert_eq!(got, want, "instance {it}, destination {dest}, router {r}");
                    let dom = want
                        .values()
                        .fold(cursor_bdd::Bdd::FALSE, |a, &b| ctx.mgr.or(a, b));
                    assert_eq!(dag.settled[r as usize], dom);
                    compared += 1;
                }

                // With targets (corridor pruning and early exit), the targets' labels are
                // unchanged.
                let k = 1 + rng.index(n as usize);
                let mut targets: Vec<u32> = (0..k).map(|_| rng.index(n as usize) as u32).collect();
                targets.sort_unstable();
                targets.dedup();
                run(&mut ctx, &g, dest, &targets, &opts, &mut scratch, &mut dag).unwrap();
                for &t in &targets {
                    let want = route_costs(&mut ctx, &routes[t as usize]);
                    let got = dag_costs(&mut ctx, &dag, t);
                    assert_eq!(got, want, "instance {it}, destination {dest}, target {t}");
                }
            }
        }
    }
    eprintln!("executor_matches_alg3: {INSTANCES} instances, {compared} router maps compared");
}
