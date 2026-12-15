//! Refinement of the update set of IGP runs (`igp::run_refined`, `Options::igp_refine`,
//! design.md, section 7, "Refinement of the update set") on generated IGP inputs, as `cursor
//! gen` makes them, with and without ECMP.
//!
//! - `same_violations`: `analyze` gives the same unsafe instances with and without refinement,
//!   and every instance's violation is the same Boolean function. The covers may differ (another
//!   variable set and order), so the violations are rebuilt from the clauses, per instance, as an
//!   OR of cubes in one fresh manager with update `u` as variable `u`, and the handles compared.
//! - `same_synthesis_outcome`: `synthesize` succeeds or fails the same way with and without
//!   refinement, and each order found passes `check_sequence` and a concrete walk of its
//!   prefixes (test code, linear in the number of updates).
//! - `fixpoint`: for the runs the pipeline plans (block-cut tree) and for runs on the whole
//!   graph, after `run_refined` the use test adds nothing (`igp::used_updates` lies inside the
//!   kept set), the variables of the last round are kept updates, and the kept set lies inside
//!   the updates an unrefined run allocates.

use std::collections::BTreeMap;
use std::mem::discriminant;

use cursor_bdd::{Bdd, Manager};
use cursor_core::blocks::{plan_igp_task, BlockCut, IgpPlan};
use cursor_core::igp::{self, Graph, IgpOptions, IgpScratch, LabelDag};
use cursor_core::sym::Ctx;
use cursor_core::{analyze, synthesize, Options};
use cursor_model::{Network, Target};
use cursor_rules::{check_sequence, ClauseDb};
use cursor_scenarios::{generate, topology, Params, Scenario};
use cursor_testkit::brute::{prefix_assignment, State};

/// `cursor gen <scenario> --topology <topo> --flows <flows> --seed <seed>`.
fn input(scenario: &str, topo: &str, flows: usize, seed: u64) -> (String, Network) {
    let name = format!("{scenario} {topo} flows {flows} seed {seed}");
    let params = Params {
        seed,
        flows,
        ..Params::default()
    };
    let t = topology(topo, seed).unwrap();
    let sc: Scenario = scenario.parse().unwrap();
    let net = Network::from_spec(&generate(sc, &t, &params).unwrap()).unwrap();
    (name, net)
}

/// Inputs of every test of this file. The 20-flow inputs have several flows towards one
/// destination.
const INPUTS: [(&str, &str, usize, u64); 14] = [
    ("double-igp", "abilene", 5, 0),
    ("double-igp", "abilene", 20, 1),
    ("halve-igp", "abilene", 5, 2),
    ("halve-igp", "abilene", 20, 0),
    ("double-igp", "ba:30:2", 5, 0),
    ("double-igp", "ba:30:2", 20, 1),
    ("halve-igp", "ba:30:2", 5, 2),
    ("halve-igp", "ba:30:2", 20, 3),
    ("double-igp", "ba:50:2", 5, 0),
    ("halve-igp", "ba:50:2", 5, 1),
    ("double-igp", "ba:50:2", 5, 2),
    ("double-igp", "ba:50:2", 20, 1),
    ("double-igp", "ba:50:2", 20, 2),
    ("halve-igp", "ba:50:2", 20, 3),
];

/// Inputs of `tests/fallback.rs` (only `same_violations`; slower).
const FALLBACK: [(&str, &str, usize, u64); 12] = [
    ("double-igp", "abilene", 20, 0),
    ("double-igp", "abilene", 50, 4),
    ("double-igp", "ba:50:2", 20, 0),
    ("double-igp", "ba:50:2", 20, 4),
    ("double-igp", "ba:50:2", 50, 0),
    ("double-igp", "ba:50:2", 50, 1),
    ("double-igp", "ba:50:2", 50, 2),
    ("double-igp", "ba:50:2", 50, 4),
    ("halve-igp", "ba:50:2", 50, 1),
    ("double-igp", "ba:50:2", 20, 3),
    ("halve-igp", "abilene", 50, 2),
    ("halve-igp", "ba:50:2", 20, 3),
];

fn opts(refine: bool, ecmp: bool) -> Options {
    Options {
        igp_refine: refine,
        ecmp,
        ..Options::default()
    }
}

/// Per instance (index into `Network::properties`): the OR of its clauses' cubes in `m`, where
/// update `u` is variable `u`. Instances without a clause are FALSE.
fn violations(m: &mut Manager, db: &ClauseDb, instances: usize) -> Vec<Bdd> {
    let mut out = vec![Bdd::FALSE; instances];
    for (lits, prov) in db.iter() {
        let mut cube = Bdd::TRUE;
        for l in lits {
            let x = m.lit(l.update(), l.is_positive());
            cube = m.and(cube, x);
        }
        let f = &mut out[prov as usize];
        *f = m.or(*f, cube);
    }
    out
}

fn check_same_violations(list: &[(&str, &str, usize, u64)], ecmps: &[bool]) {
    for &(sc, topo, flows, seed) in list {
        let (name, net) = input(sc, topo, flows, seed);
        for &ecmp in ecmps {
            let a = analyze(&net, &opts(false, ecmp)).unwrap();
            let b = analyze(&net, &opts(true, ecmp)).unwrap();
            assert_eq!(a.unsafe_instances, b.unsafe_instances, "{name} ecmp {ecmp}");
            let mut m = Manager::new();
            for _ in 0..net.num_updates() {
                m.new_var();
            }
            let k = net.properties.len();
            let fa = violations(&mut m, &a.clauses, k);
            let fb = violations(&mut m, &b.clauses, k);
            for i in 0..k {
                assert_eq!(
                    fa[i],
                    fb[i],
                    "{name} ecmp {ecmp}: instance {i} ({}) has different violations",
                    net.describe_property(&net.properties[i])
                );
            }
            eprintln!(
                "{name} ecmp {ecmp}: {k} instances, {} and {} clauses, runs {} and {}, \
                 labels {} and {}, peak {} and {} nodes",
                a.clauses.len(),
                b.clauses.len(),
                a.stats.igp_rounds,
                b.stats.igp_rounds,
                a.stats.labels,
                b.stats.labels,
                a.stats.peak_nodes,
                b.stats.peak_nodes
            );
        }
    }
}

#[test]
fn same_violations() {
    check_same_violations(&INPUTS, &[true, false]);
}

#[test]
fn same_violations_fallback_inputs() {
    check_same_violations(&FALLBACK, &[true]);
}

#[test]
fn same_synthesis_outcome() {
    for &(sc, topo, flows, seed) in &INPUTS {
        let (name, net) = input(sc, topo, flows, seed);
        let g = Graph::from_network(&net);
        let nu = net.num_updates();
        for ecmp in [true, false] {
            let ra = synthesize(&net, &opts(false, ecmp));
            let rb = synthesize(&net, &opts(true, ecmp));
            match (&ra, &rb) {
                (Ok(_), Ok(_)) => {}
                (Err(ea), Err(eb)) => {
                    assert_eq!(
                        discriminant(ea),
                        discriminant(eb),
                        "{name} ecmp {ecmp}: {ea:?} / {eb:?}"
                    );
                }
                _ => panic!("{name} ecmp {ecmp}: the modes disagree: {ra:?} / {rb:?}"),
            }
            for (what, r) in [("unrefined", &ra), ("refined", &rb)] {
                let Ok(out) = r else {
                    eprintln!("{name} ecmp {ecmp} ({what}): {:?}", r.as_ref().err());
                    continue;
                };
                assert_eq!(
                    check_sequence(&out.clauses, &out.sequence, nu),
                    Ok(()),
                    "{name} ecmp {ecmp} ({what})"
                );
                for k in 0..=nu {
                    let a = prefix_assignment(nu, &out.sequence, k);
                    let mut st = State::new(&net, &g, &a, ecmp);
                    for p in &net.properties {
                        assert!(
                            !st.violated(p),
                            "{name} ecmp {ecmp} ({what}): {} violated after {k} updates",
                            net.describe_property(p)
                        );
                    }
                }
                eprintln!(
                    "{name} ecmp {ecmp} ({what}): {} updates, {} rules, {} levels",
                    nu,
                    out.clauses.len(),
                    out.levels.len()
                );
            }
        }
    }
}

/// The checks of `fixpoint` for one run (`nodes`: `run_within`, otherwise `run`). Returns the
/// number of rounds.
#[allow(clippy::too_many_arguments)]
fn check_fixpoint(
    name: &str,
    g: &Graph,
    nu: usize,
    dest: u32,
    targets: &[u32],
    nodes: Option<&[u32]>,
    ecmp: bool,
    scratch: &mut IgpScratch,
    dag: &mut LabelDag,
) -> u32 {
    let o = IgpOptions {
        ecmp,
        collect: true,
        max_nodes: 1 << 25,
        ..IgpOptions::default()
    };
    let mut ctx = Ctx::new(nu);
    let rounds = igp::run_refined(&mut ctx, g, dest, targets, nodes, &o, scratch, dag).unwrap();
    let mut kept = scratch.refined_updates().to_vec();
    kept.sort_unstable();
    for u in igp::used_updates(dag, g, targets, nu) {
        assert!(
            kept.binary_search(&u).is_ok(),
            "{name}: the use test adds update {u}"
        );
    }
    for (_, u) in ctx.vars.allocated() {
        assert!(kept.binary_search(&u).is_ok(), "{name}: variable of {u}");
    }
    let mut full = Ctx::new(nu);
    match nodes {
        Some(ns) => igp::run_within(&mut full, g, dest, targets, ns, &o, scratch, dag),
        None => igp::run(&mut full, g, dest, targets, &o, scratch, dag),
    }
    .unwrap();
    let mut alloc: Vec<u32> = full.vars.allocated().map(|(_, u)| u).collect();
    alloc.sort_unstable();
    for u in &kept {
        assert!(
            alloc.binary_search(u).is_ok(),
            "{name}: kept update {u} has no variable in the unrefined run"
        );
    }
    rounds
}

#[test]
fn fixpoint() {
    let (mut runs, mut max_rounds) = (0usize, 0u32);
    for &(sc, topo, flows, seed) in &INPUTS {
        let (name, net) = input(sc, topo, flows, seed);
        let g = Graph::from_network(&net);
        let bc = BlockCut::new(&g);
        let nu = net.num_updates();
        let mut tasks: BTreeMap<u32, Vec<(u32, cursor_model::Property)>> = BTreeMap::new();
        for (i, p) in net.properties.iter().enumerate() {
            if let Target::Router(d) = p.dst {
                tasks.entry(d).or_default().push((i as u32, *p));
            }
        }
        let mut scratch = IgpScratch::new();
        let mut dag = LabelDag::new();
        let mut plan = IgpPlan::default();
        for ecmp in [true, false] {
            for (&dest, props) in &tasks {
                let what = format!("{name} ecmp {ecmp}, destination {}", net.router_name(dest));
                // As the pipeline plans it.
                plan_igp_task(&bc, dest, props, &mut plan);
                for run in &plan.runs {
                    let r = check_fixpoint(
                        &what,
                        &g,
                        nu,
                        run.dest,
                        &run.targets,
                        Some(&run.nodes),
                        ecmp,
                        &mut scratch,
                        &mut dag,
                    );
                    max_rounds = max_rounds.max(r);
                    runs += 1;
                }
                // On the whole graph, towards the sources.
                let mut targets: Vec<u32> = props.iter().map(|&(_, p)| p.src).collect();
                targets.sort_unstable();
                targets.dedup();
                let r = check_fixpoint(
                    &what,
                    &g,
                    nu,
                    dest,
                    &targets,
                    None,
                    ecmp,
                    &mut scratch,
                    &mut dag,
                );
                max_rounds = max_rounds.max(r);
                runs += 1;
            }
        }
    }
    eprintln!("{runs} runs, at most {max_rounds} rounds");
    assert!(runs > 0);
}
