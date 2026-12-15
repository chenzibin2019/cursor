//! Cover extraction in the context's own manager and the hard node limit, on inputs of the
//! scenario generators (as `cursor gen` writes them):
//!
//! - `Ctx::emit_clauses` (bounded extraction after an import into the cover manager) gives
//!   cube for cube the clauses of the plain `isop` in the task's manager, under both variable
//!   orders of the IGP run, also when its collections run during the extraction (budgets of
//!   two, four and eight times the violation);
//! - under budgets below what an unlimited run holds, `analyze` succeeds with the clauses of the
//!   unlimited run or fails with `TaskTooLarge`, and no manager ever holds more than twice the
//!   budget, in any phase; a budget far too small fails as before;
//! - a cube limit below a cover's size is the cube error, as before.

use std::sync::OnceLock;

use cursor_bdd::Bdd;
use cursor_core::fwd::{waypoint_violation, FwdScratch};
use cursor_core::igp::{run, Graph, IgpOptions, IgpScratch, LabelDag, VarOrder};
use cursor_core::sym::{CoverError, Ctx};
use cursor_core::{analyze, Error, Options};
use cursor_model::{Network, PropertyKind, Target};
use cursor_rules::{ClauseDb, Lit};
use cursor_scenarios::{generate, topology, Params, Scenario};

/// `cursor gen <scenario> --topology <topo> --flows <flows> --seed <seed>`.
const INPUTS: [(&str, &str, usize, u64); 5] = [
    ("double-igp", "ba:30:2", 4, 0),
    ("double-igp", "ba:40:2", 4, 0),
    ("double-igp", "ba:60:2", 4, 1),
    ("double-igp", "ba:60:2", 4, 2),
    ("halve-igp", "ba:40:2", 4, 0),
];

fn networks() -> &'static [(String, Network)] {
    static NETS: OnceLock<Vec<(String, Network)>> = OnceLock::new();
    NETS.get_or_init(|| {
        INPUTS
            .iter()
            .map(|&(scenario, topo, flows, seed)| {
                let params = Params {
                    seed,
                    flows,
                    ..Params::default()
                };
                let t = topology(topo, seed).unwrap();
                let sc: Scenario = scenario.parse().unwrap();
                let net = Network::from_spec(&generate(sc, &t, &params).unwrap()).unwrap();
                (format!("{scenario} {topo} flows {flows} seed {seed}"), net)
            })
            .collect()
    })
}

fn opts(max_bdd_nodes: usize) -> Options {
    Options {
        threads: 1,
        max_bdd_nodes,
        ..Options::default()
    }
}

/// The clauses of `viol` from the plain `isop` in the context's own manager, sorted as
/// `emit_clauses` sorts them.
fn plain_clauses(ctx: &mut Ctx, viol: Bdd, provenance: u32, db: &mut ClauseDb) {
    let mut cubes: Vec<Vec<cursor_bdd::Lit>> = Vec::new();
    ctx.mgr.isop(viol, |c| cubes.push(c.to_vec()));
    let mut clauses: Vec<Vec<Lit>> = cubes
        .iter()
        .map(|c| {
            let mut out = Vec::new();
            ctx.cube_to_clause(c, &mut out);
            out
        })
        .collect();
    clauses.sort_unstable_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
    for c in &clauses {
        db.push(c, provenance);
    }
}

/// Every waypoint violation of `net` that is not violated at a corner, from one IGP run per
/// instance with its source as the target under the variable order `order`, passed to `visit`
/// with its instance.
fn for_each_violation(net: &Network, order: VarOrder, mut visit: impl FnMut(&mut Ctx, u32, Bdd)) {
    let g = Graph::from_network(net);
    let mut ctx = Ctx::new(net.num_updates());
    let mut scratch = IgpScratch::new();
    let mut dag = LabelDag::new();
    let mut fwd = FwdScratch::new();
    for (i, p) in net.properties.iter().enumerate() {
        let (Target::Router(d), PropertyKind::Waypoint { via }) = (p.dst, p.kind) else {
            continue;
        };
        ctx.reset();
        let iopts = IgpOptions {
            order,
            ..IgpOptions::default()
        };
        run(&mut ctx, &g, d, &[p.src], &iopts, &mut scratch, &mut dag).unwrap();
        let viol = waypoint_violation(&mut ctx.mgr, &dag, p.src, via, &mut fwd);
        if viol.is_false() || ctx.mgr.eval_uniform(viol, false) || ctx.mgr.eval_uniform(viol, true)
        {
            continue;
        }
        visit(&mut ctx, i as u32, viol);
    }
}

#[test]
fn emit_clauses_gives_the_cubes_of_plain_isop() {
    let (mut compared, mut with_collections, mut too_large) = (0usize, 0usize, 0usize);
    for order in [VarOrder::Boundary, VarOrder::FirstUse] {
        for (name, net) in networks() {
            for_each_violation(net, order, |ctx, i, viol| {
                let size = ctx.mgr.node_count(viol);
                let nodes = ctx.mgr.num_nodes();
                // No budget: no collection for violations of this size.
                let mut db = ClauseDb::new();
                let cubes = ctx.emit_clauses(viol, i, usize::MAX, &mut db).unwrap();
                assert_eq!(
                    ctx.mgr.num_nodes(),
                    nodes,
                    "{name}: the task's manager is untouched"
                );
                // Budgets of a few times the violation: the extraction collects as it goes, or
                // gives up.
                for factor in [2, 4, 8] {
                    let b = factor * size + 64;
                    ctx.set_node_budget(b);
                    let gcs = ctx.stats.cover_collections;
                    let mut tight = ClauseDb::new();
                    match ctx.emit_clauses(viol, i, usize::MAX, &mut tight) {
                        Ok(k) => {
                            assert_eq!(k, cubes);
                            assert_eq!(tight, db, "{name}: instance {i}, budget {b}");
                            if ctx.stats.cover_collections > gcs {
                                with_collections += 1;
                            }
                        }
                        Err(CoverError::TooManyNodes { limit }) => {
                            assert_eq!(limit, b);
                            assert!(tight.is_empty());
                            too_large += 1;
                        }
                        Err(e) => panic!("{name}: {e:?}"),
                    }
                }
                ctx.set_node_budget(usize::MAX);
                let mut plain = ClauseDb::new();
                plain_clauses(ctx, viol, i, &mut plain);
                assert_eq!(db, plain, "{name}: instance {i}");
                assert_eq!(db.len(), cubes);
                compared += 1;
            });
        }
    }
    eprintln!(
        "cover: {compared} violations, {with_collections} extractions with collections, \
         {too_large} over the node budget"
    );
    assert!(
        compared >= 20 && with_collections >= 6 && too_large >= 3,
        "{compared}, {with_collections}, {too_large}"
    );
}

#[test]
fn budget_bounds_every_phase() {
    let (mut ok, mut failed, mut below_cover) = (0usize, 0usize, 0usize);
    for (name, net) in networks() {
        let free = analyze(net, &opts(usize::MAX)).unwrap();
        let peak = free.stats.peak_nodes;
        let cover_peak = free.stats.cover_peak_nodes;
        assert!(cover_peak > 0 && cover_peak <= peak, "{name}");
        for k in [6usize, 4, 3, 2] {
            let b = peak * k / 8;
            match analyze(net, &opts(b)) {
                Ok(a) => {
                    assert_eq!(a.clauses, free.clauses, "{name}, budget {b}");
                    assert_eq!(a.unsafe_instances, free.unsafe_instances);
                    assert!(
                        a.stats.peak_nodes <= 2 * b,
                        "{name}, budget {b}: peak {}",
                        a.stats.peak_nodes
                    );
                    ok += 1;
                }
                Err(Error::TaskTooLarge { what, limit }) => {
                    assert_eq!(limit, b);
                    assert!(what.contains("IGP task"), "{what}");
                    failed += 1;
                }
                Err(e) => panic!("{name}, budget {b}: {e:?}"),
            }
            below_cover += usize::from(b < cover_peak);
            // The same phases by hand, whatever the outcome: no manager passes twice the budget.
            let mut most = 0usize;
            let g = Graph::from_network(net);
            let mut ctx = Ctx::new(net.num_updates());
            let (mut scratch, mut dag, mut fwd) =
                (IgpScratch::new(), LabelDag::new(), FwdScratch::new());
            let iopts = IgpOptions {
                max_nodes: b,
                collect: true,
                ..IgpOptions::default()
            };
            for (i, p) in net.properties.iter().enumerate() {
                let (Target::Router(d), PropertyKind::Waypoint { via }) = (p.dst, p.kind) else {
                    continue;
                };
                ctx.reset();
                ctx.set_node_budget(b);
                if run(&mut ctx, &g, d, &[p.src], &iopts, &mut scratch, &mut dag).is_ok() {
                    let viol = waypoint_violation(&mut ctx.mgr, &dag, p.src, via, &mut fwd);
                    if !ctx.mgr.overflowed() && !viol.is_const() {
                        let mut db = ClauseDb::new();
                        let _ = ctx.emit_clauses(viol, i as u32, usize::MAX, &mut db);
                    }
                }
                most = most
                    .max(ctx.mgr.stats().peak_nodes)
                    .max(ctx.cover_stats().peak_nodes);
            }
            assert!(most <= 2 * b, "{name}, budget {b}: {most}");
        }
        // Far too small: the run fails, as before.
        match analyze(net, &opts(10)) {
            Err(Error::TaskTooLarge { what, limit: 10 }) => {
                assert!(what.contains("IGP task"), "{what}");
            }
            other => panic!("{name}: expected TaskTooLarge, got {other:?}"),
        }
    }
    eprintln!(
        "budget: {ok} runs within, {failed} over, {below_cover} with a budget below the \
         unbounded cover peak"
    );
    assert!(
        ok > 0 && failed > 0 && below_cover > 0,
        "{ok}, {failed}, {below_cover}"
    );
}

#[test]
fn cube_limit_stops_early() {
    for (name, net) in networks() {
        let free = analyze(net, &opts(usize::MAX)).unwrap();
        // The largest cover of one instance.
        let mut per_instance = vec![0usize; net.properties.len()];
        for c in 0..free.clauses.len() {
            per_instance[free.clauses.provenance(c) as usize] += 1;
        }
        let largest = *per_instance.iter().max().unwrap();
        assert!(largest >= 2, "{name}");
        let o = Options {
            max_cubes_per_property: largest - 1,
            ..opts(usize::MAX)
        };
        match analyze(net, &o) {
            Err(Error::TooManyCubes { instance, limit }) => {
                assert_eq!(limit, largest - 1);
                assert!(
                    per_instance[instance] > limit,
                    "{name}: instance {instance}"
                );
            }
            other => panic!("{name}: expected TooManyCubes, got {other:?}"),
        }
        // At the size of the largest cover nothing changes.
        let o = Options {
            max_cubes_per_property: largest,
            ..opts(usize::MAX)
        };
        assert_eq!(analyze(net, &o).unwrap().clauses, free.clauses, "{name}");
    }
}
