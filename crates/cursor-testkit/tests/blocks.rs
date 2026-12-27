//! The block-cut reductions (`cursor_core::blocks`) against the brute force and against the
//! unreduced executor, on random networks that have articulation points and pendant parts:
//! trees with a few chords, and chains of small cycles with pendant trees. At most 10 updates,
//! drawn from `set_weight` (both directions or one), `add_link` and `remove_link`.

use std::collections::BTreeSet;

use cursor_bdd::Bdd;
use cursor_core::blocks::{plan_igp_task, BlockCut, Chain, IgpPlan, WaypointReduction};
use cursor_core::fwd::{multipath_violation, waypoint_violation, FwdScratch};
use cursor_core::igp::{run, run_within, Graph, IgpOptions, IgpScratch, LabelDag};
use cursor_core::sym::Ctx;
use cursor_core::{analyze, Corner, Options, UnsafeInstance};
use cursor_model::spec::{Delta, Dst, LinkSpec, PropertySpec, UpdateSpec};
use cursor_model::{Network, Property, PropertyKind, Spec, Target};
use cursor_testkit::brute::{assignment, eval, violated};
use cursor_testkit::Rng;

const INSTANCES: usize = 2500;

fn name(i: usize) -> String {
    format!("R{i}")
}

/// Undirected edges of a random topology with articulation points.
fn topology(rng: &mut Rng) -> (usize, BTreeSet<(usize, usize)>) {
    let mut edges = BTreeSet::new();
    if rng.chance(1, 2) {
        // A random tree plus up to two chords.
        let n = rng.range(3, 10) as usize;
        for i in 1..n {
            edges.insert((rng.index(i), i));
        }
        for _ in 0..rng.index(3) {
            let (a, b) = (rng.index(n), rng.index(n));
            if a != b {
                edges.insert((a.min(b), a.max(b)));
            }
        }
        (n, edges)
    } else {
        // A chain of small cycles (2 to 4 nodes, a 2-cycle being one link), each attached to
        // a random node of the previous one, then a few pendant nodes.
        let mut n = 1usize;
        let mut prev: Vec<usize> = vec![0];
        for _ in 0..rng.range(1, 3) {
            let at = prev[rng.index(prev.len())];
            let size = rng.range(2, 4) as usize;
            let mut cycle = vec![at];
            for _ in 1..size {
                cycle.push(n);
                n += 1;
            }
            for k in 0..cycle.len() {
                let (a, b) = (cycle[k], cycle[(k + 1) % cycle.len()]);
                if a != b {
                    edges.insert((a.min(b), a.max(b)));
                }
            }
            prev = cycle;
        }
        for _ in 0..rng.index(3) {
            let at = rng.index(n);
            edges.insert((at, n));
            n += 1;
        }
        (n, edges)
    }
}

fn random_net(rng: &mut Rng, existence: bool, max_weight: u64) -> Network {
    let (n, linked) = topology(rng);
    let mut spec = Spec::new((0..n).map(name));
    let w = |rng: &mut Rng| rng.range(1, max_weight) as u32;
    let initial: Vec<(usize, usize)> = linked.iter().copied().collect();
    for &(a, b) in &initial {
        if rng.chance(1, 6) {
            spec.links
                .push(LinkSpec::asymmetric(name(a), name(b), w(rng), w(rng)));
        } else {
            spec.links.push(LinkSpec::new(name(a), name(b), w(rng)));
        }
    }
    let mut touched: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut added: BTreeSet<(usize, usize)> = BTreeSet::new();
    let nupd = rng.index(11);
    for u in 0..nupd {
        for _attempt in 0..20 {
            let kind = rng.index(5);
            let (a, b) = initial[rng.index(initial.len())];
            let (a, b) = if rng.chance(1, 2) { (a, b) } else { (b, a) };
            let free = !touched.contains(&(a, b)) && !touched.contains(&(b, a));
            let delta = match kind {
                0 | 1 if free => {
                    touched.insert((a, b));
                    touched.insert((b, a));
                    Delta::set_weight(name(a), name(b), w(rng))
                }
                2 if !touched.contains(&(a, b)) => {
                    touched.insert((a, b));
                    Delta::set_weight_directed(name(a), name(b), w(rng))
                }
                3 if existence => {
                    let (x, y) = (rng.index(n), rng.index(n));
                    let p = (x.min(y), x.max(y));
                    if x == y || linked.contains(&p) || added.contains(&p) {
                        continue;
                    }
                    added.insert(p);
                    Delta::add_link(name(x), name(y), w(rng))
                }
                4 if existence && free => {
                    touched.insert((a, b));
                    touched.insert((b, a));
                    Delta::remove_link(name(a), name(b))
                }
                _ => continue,
            };
            spec.updates
                .push(UpdateSpec::new(format!("u{u}"), vec![delta]));
            break;
        }
    }
    // Properties: mostly waypoints, with the waypoint often an articulation point or an
    // endpoint, so that every reduction case occurs; some multi-path and reachability.
    for _ in 0..rng.range(1, 6) {
        let s = rng.index(n);
        let mut d = rng.index(n - 1);
        if d >= s {
            d += 1;
        }
        let p = match rng.index(6) {
            0 => PropertySpec::multipath(name(s), Dst::router(name(d)), rng.range(1, 3) as u32),
            1 => PropertySpec::reachability(name(s), Dst::router(name(d))),
            2 => {
                let via = if rng.chance(1, 2) { s } else { d };
                PropertySpec::waypoint(name(s), Dst::router(name(d)), name(via))
            }
            _ => PropertySpec::waypoint(name(s), Dst::router(name(d)), name(rng.index(n))),
        };
        spec.properties.push(p);
    }
    Network::from_spec(&spec)
        .unwrap_or_else(|e| panic!("generated spec does not lower: {e}\n{}", spec.to_json()))
}

fn violation(ctx: &mut Ctx, dag: &LabelDag, p: &Property, fs: &mut FwdScratch) -> Bdd {
    match p.kind {
        PropertyKind::Reachability => !dag.settled[p.src as usize],
        PropertyKind::Waypoint { via } => waypoint_violation(&mut ctx.mgr, dag, p.src, via, fs),
        PropertyKind::MultiPath { min_paths } => {
            multipath_violation(&mut ctx.mgr, dag, p.src, min_paths, fs)
        }
    }
}

/// Counts of what the planner decided, for the report and to make sure every case is tested.
#[derive(Default, Debug)]
struct Seen {
    never: usize,
    always: usize,
    within: usize,
    chain: usize,
    restricted_runs: usize,
    dropped_nodes: usize,
    assignments: usize,
}

fn check_instance(net: &Network, it: usize, seen: &mut Seen) {
    let g = Graph::from_network(net);
    let bc = BlockCut::new(&g);
    let nu = net.num_updates();
    let mut ctx = Ctx::new(nu);
    let mut scratch = IgpScratch::new();
    let mut full = LabelDag::new();
    let mut part = LabelDag::new();
    let mut fs = FwdScratch::new();
    let mut plan = IgpPlan::default();
    let mut chain = Chain::default();
    for d in 0..g.num_nodes() as u32 {
        let props: Vec<(u32, Property)> = net
            .properties
            .iter()
            .enumerate()
            .filter(|(_, p)| p.dst == Target::Router(d))
            .map(|(i, p)| (i as u32, *p))
            .collect();
        if props.is_empty() {
            continue;
        }
        for &(_, p) in &props {
            if let PropertyKind::Waypoint { via } = p.kind {
                let connected = bc.chain(p.src, d, &mut chain);
                match bc.classify_waypoint(p.src, d, via, &chain, connected) {
                    WaypointReduction::Never => seen.never += 1,
                    WaypointReduction::Always => seen.always += 1,
                    WaypointReduction::Within { .. } => seen.within += 1,
                    WaypointReduction::Chain => seen.chain += 1,
                }
            }
        }
        plan_igp_task(&bc, d, &props, &mut plan);
        for ecmp in [true, false] {
            // One context for both runs, so that equal functions are equal handles.
            ctx.reset();
            let opts = IgpOptions {
                ecmp,
                max_nodes: usize::MAX,
                collect: false,
                ..IgpOptions::default()
            };
            run(&mut ctx, &g, d, &[], &opts, &mut scratch, &mut full).unwrap();
            let mut reduced: Vec<(u32, Property, Bdd)> = Vec::new();
            for &(i, always) in &plan.decided {
                let p = net.properties[i as usize];
                reduced.push((i, p, if always { Bdd::TRUE } else { Bdd::FALSE }));
            }
            for r in &plan.runs {
                run_within(
                    &mut ctx,
                    &g,
                    r.dest,
                    &r.targets,
                    &r.nodes,
                    &opts,
                    &mut scratch,
                    &mut part,
                )
                .unwrap();
                if r.nodes.len() < g.num_nodes() {
                    seen.restricted_runs += 1;
                    seen.dropped_nodes += g.num_nodes() - r.nodes.len();
                }
                for &(i, rp) in &r.items {
                    let v = violation(&mut ctx, &part, &rp, &mut fs);
                    reduced.push((i, net.properties[i as usize], v));
                }
            }
            assert_eq!(reduced.len(), props.len());
            for &(i, p, v) in &reduced {
                // Equal to the unreduced executor: the same function, hence the same handle.
                let want = violation(&mut ctx, &full, &p, &mut fs);
                assert_eq!(
                    v,
                    want,
                    "instance {it}: {} (ecmp {ecmp}), reduced and full runs differ",
                    net.describe_property(&p)
                );
                // And to the concrete check in every state.
                for mask in 0..(1u64 << nu) {
                    let a = assignment(nu, mask);
                    assert_eq!(
                        eval(&ctx, v, &a),
                        violated(net, &g, &a, &p, ecmp),
                        "instance {it}, property {i}: {} (ecmp {ecmp}) at {a:?}",
                        net.describe_property(&p)
                    );
                    seen.assignments += 1;
                }
            }
        }
    }
}

#[test]
fn reductions_match_brute_force_and_full_runs() {
    let mut rng = Rng::new(0x0b10_cc07);
    let mut seen = Seen::default();
    for it in 0..INSTANCES {
        let net = random_net(&mut rng, it % 3 != 2, if it % 2 == 0 { 10 } else { 3 });
        check_instance(&net, it, &mut seen);
    }
    eprintln!("block reductions: {INSTANCES} networks, {seen:?}");
    // Every case of the classification occurred, and restricted runs dropped nodes.
    assert!(seen.never > 0 && seen.always > 0 && seen.within > 0 && seen.chain > 0);
    assert!(seen.dropped_nodes > 0);
}

/// End to end: `analyze` (which plans every weighted IGP task through the block-cut tree)
/// agrees with the brute force on these networks, including the instances decided statically.
#[test]
fn analyze_on_networks_with_articulation_points() {
    const NETS: usize = 2500;
    let mut rng = Rng::new(0xa57_1c07);
    let mut checks = 0usize;
    let mut unsafe_seen = 0usize;
    for it in 0..NETS {
        let net = random_net(&mut rng, it % 3 != 2, if it % 2 == 0 { 10 } else { 3 });
        let ecmp = it % 3 != 1;
        let g = Graph::from_network(&net);
        let nu = net.num_updates();
        let an = analyze(
            &net,
            &Options {
                threads: 1,
                ecmp,
                ..Options::default()
            },
        )
        .unwrap();
        let mut expect_unsafe = Vec::new();
        for (i, p) in net.properties.iter().enumerate() {
            for (corner, a) in [
                (Corner::Initial, vec![false; nu]),
                (Corner::Target, vec![true; nu]),
            ] {
                if violated(&net, &g, &a, p, ecmp) {
                    expect_unsafe.push(UnsafeInstance {
                        instance: i,
                        corner,
                    });
                }
            }
        }
        assert_eq!(an.unsafe_instances, expect_unsafe, "instance {it}");
        unsafe_seen += expect_unsafe.len();
        for (i, p) in net.properties.iter().enumerate() {
            if expect_unsafe.iter().any(|u| u.instance == i) {
                continue;
            }
            for mask in 0..(1u64 << nu) {
                let a = assignment(nu, mask);
                let by_clause = (0..an.clauses.len()).any(|c| {
                    an.clauses.provenance(c) == i as u32
                        && an
                            .clauses
                            .clause(c)
                            .iter()
                            .all(|l| a[l.update() as usize] == l.is_positive())
                });
                assert_eq!(
                    by_clause,
                    violated(&net, &g, &a, p, ecmp),
                    "instance {it}: {} (ecmp {ecmp}) at {a:?}",
                    net.describe_property(p)
                );
                checks += 1;
            }
        }
    }
    eprintln!(
        "analyze with articulation points: {NETS} networks, {unsafe_seen} unsafe corners, {checks} assignment checks"
    );
}
