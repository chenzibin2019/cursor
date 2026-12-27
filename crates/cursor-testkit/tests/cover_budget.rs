//! Cover extraction in the context's own manager and the hard node limit, on inputs of the
//! scenario generators (as `cursor gen` writes them):
//!
//! - `Ctx::emit_clauses` with `CoverOrder::Same` (bounded extraction after an import into the
//!   cover manager) gives cube for cube the clauses of the plain `isop` in the task's manager,
//!   under both variable orders of the IGP run, also when its collections run during the
//!   extraction (budgets of two, four and eight times the violation);
//! - with `CoverOrder::Weight` (the default) on larger generated inputs, the clauses of every
//!   violation form an irredundant prime cover of it, whether or not it was extracted in the
//!   weight order, and many violations really are;
//! - under budgets below what an unlimited run holds, `analyze` succeeds with the clauses of the
//!   unlimited run or fails with `TaskTooLarge`, and no manager ever holds more than twice the
//!   budget, in any phase; a budget far too small fails as before;
//! - a cube limit below a cover's size is the cube error, as before.

use std::collections::HashSet;
use std::sync::OnceLock;

use cursor_bdd::{Bdd, Manager};
use cursor_core::fwd::{waypoint_violation, FwdScratch};
use cursor_core::igp::{run, Graph, IgpOptions, IgpScratch, LabelDag, VarOrder};
use cursor_core::sym::{CoverError, CoverOrder, Ctx, COVER_REORDER_MIN_NODES, COVER_REORDER_RATIO};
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

/// Inputs of `weight_order_gives_an_irredundant_prime_cover`, with violations large enough to
/// be rebuilt.
const LARGE: [(&str, &str, usize, u64); 3] = [
    ("double-igp", "ba:40:2", 50, 0),
    ("double-igp", "ba:50:2", 50, 0),
    ("double-igp", "ba:50:2", 50, 2),
];

fn build(list: &[(&str, &str, usize, u64)]) -> Vec<(String, Network)> {
    list.iter()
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
}

fn networks() -> &'static [(String, Network)] {
    static NETS: OnceLock<Vec<(String, Network)>> = OnceLock::new();
    NETS.get_or_init(|| build(&INPUTS))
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
/// with its instance; the context extracts covers in `cover`.
fn for_each_violation(
    net: &Network,
    order: VarOrder,
    cover: CoverOrder,
    mut visit: impl FnMut(&mut Ctx, u32, Bdd),
) {
    let g = Graph::from_network(net);
    let mut ctx = Ctx::new(net.num_updates());
    ctx.set_cover_order(cover);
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
            for_each_violation(net, order, CoverOrder::Same, |ctx, i, viol| {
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

/// The cubes of the clauses of `db` (literals over update ids) in `ctx.mgr`.
fn cubes_of(ctx: &mut Ctx, db: &ClauseDb) -> Vec<(Bdd, Vec<Lit>)> {
    db.iter()
        .map(|(lits, _)| {
            let mut cube = Bdd::TRUE;
            for l in lits {
                let x = ctx.lit(l.update(), l.is_positive());
                cube = ctx.mgr.and(cube, x);
            }
            (cube, lits.to_vec())
        })
        .collect()
}

/// True if some assignment that agrees with `fixed` (per variable: its value, or free) makes
/// `f` false. A depth-first walk through the public cofactors that stops at the first FALSE;
/// `seen` holds the functions known to be TRUE under `fixed`.
fn reaches_false(m: &Manager, f: Bdd, fixed: &[Option<bool>], seen: &mut HashSet<Bdd>) -> bool {
    if f.is_const() {
        return f.is_false();
    }
    if seen.contains(&f) {
        return false;
    }
    let x = m.top_var(f).unwrap();
    let (f0, f1) = m.cofactors(f, x);
    let found = match fixed[x as usize] {
        Some(true) => reaches_false(m, f1, fixed, seen),
        Some(false) => reaches_false(m, f0, fixed, seen),
        None => reaches_false(m, f0, fixed, seen) || reaches_false(m, f1, fixed, seen),
    };
    if !found {
        seen.insert(f);
    }
    found
}

/// For the cubes `cs` of `m`: the points covered by at least one of them and (with `twice`)
/// the points covered by at least two, else FALSE; combined pairwise, which keeps far fewer
/// nodes in flight than running sums.
fn covered_once_twice(m: &mut Manager, cs: &[Bdd], twice: bool) -> (Bdd, Bdd) {
    let mut level: Vec<(Bdd, Bdd)> = cs.iter().map(|&c| (c, Bdd::FALSE)).collect();
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        for p in level.chunks(2) {
            if let [(a1, a2), (b1, b2)] = *p {
                let once = m.or(a1, b1);
                if twice {
                    let both = m.and(a1, b1);
                    let t = m.or(a2, b2);
                    next.push((once, m.or(t, both)));
                } else {
                    next.push((once, Bdd::FALSE));
                }
            } else {
                next.push(p[0]);
            }
        }
        level = next;
    }
    level.pop().unwrap_or((Bdd::FALSE, Bdd::FALSE))
}

/// The clauses of `db` are an irredundant prime cover of `viol`: their OR is `viol` (handle
/// equality), dropping any literal of a cube makes it leave `viol`, and (for covers of at most
/// 2,000 cubes) every cube has a minterm no other cube covers.
fn check_prime_irredundant(ctx: &mut Ctx, viol: Bdd, db: &ClauseDb, what: &str) {
    let vars = ctx.vars.num_vars();
    let cubes = cubes_of(ctx, db);
    assert_eq!(
        ctx.vars.num_vars(),
        vars,
        "{what}: a clause over an update not in the run"
    );
    let cs: Vec<Bdd> = cubes.iter().map(|&(c, _)| c).collect();
    let (once, twice) = covered_once_twice(&mut ctx.mgr, &cs, cubes.len() <= 2000);
    assert_eq!(once, viol, "{what}: the clauses are not the violation");
    // Prime: per variable of `ctx.mgr`, the value the walk below fixes, if any.
    let mut fixed: Vec<Option<bool>> = vec![None; vars];
    let mut seen = HashSet::new();
    for (_, lits) in &cubes {
        let var = |l: &Lit| ctx.vars.var_of(l.update()).unwrap() as usize;
        for l in lits {
            fixed[var(l)] = Some(l.is_positive());
        }
        // The cube implies the violation, so it does without `l` iff it does with `l` flipped.
        for l in lits {
            fixed[var(l)] = Some(!l.is_positive());
            seen.clear();
            assert!(
                reaches_false(&ctx.mgr, viol, &fixed, &mut seen),
                "{what}: cube {lits:?} is not prime"
            );
            fixed[var(l)] = Some(l.is_positive());
        }
        for l in lits {
            fixed[var(l)] = None;
        }
    }
    // Irredundant: a cube is redundant iff each of its points is covered by another cube too,
    // that is iff it lies inside the points covered at least twice.
    if cubes.len() <= 2000 {
        for (c, lits) in &cubes {
            assert!(
                !ctx.mgr.and_not(*c, twice).is_false(),
                "{what}: cube {lits:?} is redundant"
            );
        }
    }
}

#[test]
fn weight_order_gives_an_irredundant_prime_cover() {
    // Mutation-checked, each mutation alone: translating the cubes of a rebuilt violation
    // through the run's variable map instead of the inverse of the rebuild's fails the
    // equality with the violation; swapping the then- and else-image in `import_ordered` fails
    // it too; appending a copy of the first cube of each cover extracted in the weight order
    // (and counting it) fails the irredundance check; replacing that cube by its two halves on
    // an update outside it fails the prime check; a ratio of 0, so that no rebuild is used,
    // fails the count at the end.
    let (mut checked, mut big, mut rebuilt, mut used) = (0usize, 0usize, 0usize, 0usize);
    let mut irredundant = 0usize;
    let large = build(&LARGE);
    // The inputs of the test above under both orders of the run, the larger ones under the
    // default order only (their checks take most of the time).
    let runs = [VarOrder::Boundary, VarOrder::FirstUse]
        .into_iter()
        .flat_map(|o| networks().iter().map(move |n| (o, n)))
        .chain(large.iter().map(|n| (VarOrder::Boundary, n)));
    for (order, (name, net)) in runs {
        for_each_violation(net, order, CoverOrder::Weight, |ctx, i, viol| {
            let mut db = ClauseDb::new();
            let k = ctx.emit_clauses(viol, i, usize::MAX, &mut db).unwrap();
            assert_eq!(k, db.len());
            let rep = ctx.last_cover();
            let size = ctx.mgr.node_count(viol);
            assert_eq!(rep.nodes, size, "{name}: instance {i}");
            big += usize::from(size >= COVER_REORDER_MIN_NODES);
            rebuilt += usize::from(rep.rebuilt);
            if rep.used {
                assert!(rep.rebuilt && size >= COVER_REORDER_MIN_NODES);
                let nodes = rep.rebuilt_nodes.unwrap();
                assert!(nodes as f64 <= COVER_REORDER_RATIO * size as f64);
                used += 1;
            }
            let what = format!("{name} {order:?}: instance {i} ({size} nodes, {k} cubes)");
            check_prime_irredundant(ctx, viol, &db, &what);
            irredundant += usize::from(k <= 2000);
            checked += 1;
        });
    }
    eprintln!(
        "weight order: {checked} violations, {big} of at least {COVER_REORDER_MIN_NODES} \
         nodes, {rebuilt} rebuilt, {used} extracted in the weight order, {irredundant} checked \
         for irredundancy"
    );
    assert!(used >= 25 && checked >= 150, "{used}, {checked}");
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
