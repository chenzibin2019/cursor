//! The executor, the connectivity graph and the property DPs against the brute force: every
//! assignment of every random instance (at most 10 updates).

use cursor_core::fwd::{multipath_violation, waypoint_violation, FwdScratch};
use cursor_core::igp::{connectivity, run, Graph, IgpOptions, IgpScratch, LabelDag};
use cursor_core::sym::Ctx;
use cursor_model::{Network, Property, PropertyKind, Target};
use cursor_testkit::brute::{assignment, eval, weights, Forwarding};
use cursor_testkit::gen::{random_network, GenConfig};
use cursor_testkit::Rng;

const INSTANCES: usize = 1500;

/// The unique label of `x` true at `a`, if any (asserting there is at most one).
fn true_label(ctx: &Ctx, dag: &LabelDag, x: u32, a: &[bool]) -> Option<u32> {
    let mut found = None;
    for &i in &dag.by_node[x as usize] {
        if eval(ctx, dag.labels[i as usize].guard, a) {
            assert!(found.is_none(), "two labels of node {x} hold in one state");
            found = Some(i);
        }
    }
    found
}

/// Checks the label of `x` and its true edges against the concrete forwarding, and returns the
/// heads of the true edges.
fn check_node(
    ctx: &Ctx,
    g: &Graph,
    dag: &LabelDag,
    fwd: &Forwarding,
    x: u32,
    a: &[bool],
) -> Vec<u32> {
    let label = true_label(ctx, dag, x, a);
    let settled = eval(ctx, dag.settled[x as usize], a);
    assert_eq!(settled, fwd.reaches(x), "settled of node {x}");
    let Some(i) = label else {
        assert!(
            !fwd.reaches(x),
            "node {x} reaches the destination but has no label"
        );
        return Vec::new();
    };
    assert!(fwd.reaches(x), "node {x} has a label but cannot reach");
    let l = &dag.labels[i as usize];
    assert_eq!(l.cost, fwd.dist[x as usize], "cost of node {x}");
    let mut links = Vec::new();
    let mut heads = Vec::new();
    for e in dag.edges_of(i) {
        if eval(ctx, e.guard, a) {
            let next = &dag.labels[e.next as usize];
            let link = g.link(e.link);
            assert_eq!(link.from, x);
            assert_eq!(next.node, link.to, "edge points to a label of another node");
            assert!(
                eval(ctx, next.guard, a),
                "edge points to a label that does not hold"
            );
            links.push(e.link);
            heads.push(link.to);
        }
    }
    links.sort_unstable();
    assert_eq!(links, fwd.hops[x as usize], "next hops of node {x}");
    heads
}

fn violation(ctx: &mut Ctx, dag: &LabelDag, p: &Property, fs: &mut FwdScratch) -> cursor_bdd::Bdd {
    match p.kind {
        PropertyKind::Reachability => !dag.settled[p.src as usize],
        PropertyKind::Waypoint { via } => waypoint_violation(&mut ctx.mgr, dag, p.src, via, fs),
        PropertyKind::MultiPath { min_paths } => {
            multipath_violation(&mut ctx.mgr, dag, p.src, min_paths, fs)
        }
    }
}

fn check_instance(net: &Network, it: usize, rng: &mut Rng, stats: &mut [usize; 3]) {
    let g = Graph::from_network(net);
    let conn = connectivity(net);
    let n = g.num_nodes() as u32;
    let nu = net.num_updates();
    let mut ctx = Ctx::new(nu);
    let mut scratch = IgpScratch::new();
    let mut full = LabelDag::new();
    let mut corridor = LabelDag::new();
    let mut cdag = LabelDag::new();
    let mut fs = FwdScratch::new();
    for dest in 0..n {
        let props: Vec<Property> = net
            .properties
            .iter()
            .copied()
            .filter(|p| p.dst == Target::Router(dest))
            .collect();
        for ecmp in [true, false] {
            ctx.reset();
            let opts = IgpOptions {
                ecmp,
                max_nodes: usize::MAX,
                collect: false,
                ..IgpOptions::default()
            };
            run(&mut ctx, &g, dest, &[], &opts, &mut scratch, &mut full).unwrap();
            let mut targets: Vec<u32> = props.iter().map(|p| p.src).collect();
            for _ in 0..rng.index(3) {
                targets.push(rng.index(n as usize) as u32);
            }
            if targets.is_empty() {
                targets.push(rng.index(n as usize) as u32);
            }
            targets.sort_unstable();
            targets.dedup();
            run(
                &mut ctx,
                &g,
                dest,
                &targets,
                &opts,
                &mut scratch,
                &mut corridor,
            )
            .unwrap();
            let dcomp = conn.comp_of[dest as usize];
            let mut ctargets: Vec<u32> =
                targets.iter().map(|&t| conn.comp_of[t as usize]).collect();
            ctargets.sort_unstable();
            ctargets.dedup();
            run(
                &mut ctx,
                &conn.graph,
                dcomp,
                &ctargets,
                &opts,
                &mut scratch,
                &mut cdag,
            )
            .unwrap();
            let viols_full: Vec<_> = props
                .iter()
                .map(|p| violation(&mut ctx, &full, p, &mut fs))
                .collect();
            let viols_corr: Vec<_> = props
                .iter()
                .map(|p| violation(&mut ctx, &corridor, p, &mut fs))
                .collect();

            for mask in 0..(1u64 << nu) {
                let a = assignment(nu, mask);
                let w = weights(&g, &a);
                let fwd = Forwarding::new(&g, &w, dest, ecmp);
                // Full run: every node.
                for x in 0..n {
                    check_node(&ctx, &g, &full, &fwd, x, &a);
                }
                // Corridor run: the targets and every node on their shortest paths.
                let mut seen = vec![false; n as usize];
                let mut stack = targets.clone();
                while let Some(x) = stack.pop() {
                    if std::mem::replace(&mut seen[x as usize], true) {
                        continue;
                    }
                    stack.extend(check_node(&ctx, &g, &corridor, &fwd, x, &a));
                }
                // Connectivity: a target's component is settled exactly when it reaches.
                for &t in &targets {
                    let c = conn.comp_of[t as usize];
                    assert_eq!(
                        eval(&ctx, cdag.settled[c as usize], &a),
                        fwd.reaches(t),
                        "instance {it}: connectivity of {t} towards {dest}"
                    );
                }
                // Properties, from both runs.
                for (k, p) in props.iter().enumerate() {
                    let conc = fwd.violated(&g, p);
                    assert_eq!(
                        eval(&ctx, viols_full[k], &a),
                        conc,
                        "instance {it}: {} (ecmp {ecmp}) at {a:?}",
                        net.describe_property(p)
                    );
                    assert_eq!(eval(&ctx, viols_corr[k], &a), conc);
                    stats[0] += 1;
                }
                stats[1] += 1;
            }
            stats[2] += 1;
        }
    }
}

#[test]
fn executor_and_properties_match_brute_force() {
    let mut rng = Rng::new(0xb007_f0ce);
    let cfgs = [
        GenConfig::default(),
        GenConfig {
            max_weight: 3,
            ..GenConfig::default()
        },
        GenConfig {
            existence_changes: false,
            max_weight: 4,
            ..GenConfig::default()
        },
    ];
    let mut stats = [0usize; 3];
    for it in 0..INSTANCES {
        let net = random_network(&mut rng, &cfgs[it % cfgs.len()]);
        check_instance(&net, it, &mut rng, &mut stats);
    }
    eprintln!(
        "brute force: {INSTANCES} instances, {} runs, {} (run, assignment) pairs, {} property checks",
        stats[2], stats[1], stats[0]
    );
}
