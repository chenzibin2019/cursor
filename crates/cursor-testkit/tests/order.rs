//! The two orders of the BDD variables of an IGP run (`igp::VarOrder`, design.md, section 7,
//! "Variable order") on generated IGP inputs, as `cursor gen` makes them.
//!
//! - `same_violations`: `analyze` gives the same unsafe instances under both orders, and every
//!   instance's violation is the same Boolean function. The covers may differ (a function has
//!   several irredundant prime covers), so the violations are rebuilt from the clauses, per
//!   instance, as an OR of cubes in one fresh manager with update `u` as variable `u`, and the
//!   handles compared.
//! - `same_synthesis_outcome`: `synthesize` succeeds or fails the same way under both orders,
//!   and each order found passes `check_sequence` and a concrete walk of its prefixes (test
//!   code, linear in the number of updates).
//! - `prediction_covers_first_use`: the updates the boundary order predicts for a run contain
//!   every update a first-use run meets.

use std::collections::BTreeMap;
use std::mem::discriminant;

use cursor_bdd::{Bdd, Manager};
use cursor_core::igp::{self, boundary_order, Graph, IgpOptions, IgpScratch, LabelDag, VarOrder};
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

/// Small inputs for every test of this file.
const SMALL: [(&str, &str, usize, u64); 10] = [
    ("double-igp", "abilene", 5, 0),
    ("double-igp", "abilene", 20, 1),
    ("halve-igp", "abilene", 5, 2),
    ("halve-igp", "abilene", 20, 0),
    ("double-igp", "ba:30:2", 5, 0),
    ("double-igp", "ba:30:2", 5, 1),
    ("halve-igp", "ba:30:2", 5, 2),
    ("double-igp", "ba:50:2", 5, 0),
    ("halve-igp", "ba:50:2", 5, 1),
    ("double-igp", "ba:50:2", 5, 2),
];

/// Inputs of `tests/fallback.rs` whose rule counts after `normalize` differ between the orders
/// (the covers differ, the functions do not).
const COVERS_DIFFER: [(&str, &str, usize, u64); 4] = [
    ("double-igp", "ba:50:2", 20, 1),
    ("double-igp", "ba:50:2", 50, 1),
    ("double-igp", "ba:50:2", 50, 2),
    ("halve-igp", "ba:50:2", 50, 1),
];

fn opts(order: VarOrder) -> Options {
    Options {
        igp_order: order,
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

#[test]
fn same_violations() {
    for &(sc, topo, flows, seed) in SMALL.iter().chain(COVERS_DIFFER.iter()) {
        let (name, net) = input(sc, topo, flows, seed);
        let a = analyze(&net, &opts(VarOrder::FirstUse)).unwrap();
        let b = analyze(&net, &opts(VarOrder::Boundary)).unwrap();
        assert_eq!(a.unsafe_instances, b.unsafe_instances, "{name}");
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
                "{name}: instance {i} ({}) has different violations",
                net.describe_property(&net.properties[i])
            );
        }
        eprintln!(
            "{name}: {} instances, {} and {} clauses, labels {} and {}, peak {} and {} nodes",
            k,
            a.clauses.len(),
            b.clauses.len(),
            a.stats.labels,
            b.stats.labels,
            a.stats.peak_nodes,
            b.stats.peak_nodes
        );
    }
}

#[test]
fn same_synthesis_outcome() {
    for &(sc, topo, flows, seed) in SMALL.iter().chain(COVERS_DIFFER[..1].iter()) {
        let (name, net) = input(sc, topo, flows, seed);
        let g = Graph::from_network(&net);
        let nu = net.num_updates();
        let ra = synthesize(&net, &opts(VarOrder::FirstUse));
        let rb = synthesize(&net, &opts(VarOrder::Boundary));
        match (&ra, &rb) {
            (Ok(_), Ok(_)) => {}
            (Err(ea), Err(eb)) => {
                assert_eq!(
                    discriminant(ea),
                    discriminant(eb),
                    "{name}: {ea:?} / {eb:?}"
                );
            }
            _ => panic!("{name}: the orders disagree: {ra:?} / {rb:?}"),
        }
        for (what, r) in [("first-use", &ra), ("boundary", &rb)] {
            let Ok(out) = r else {
                eprintln!("{name} ({what}): {:?}", r.as_ref().err());
                continue;
            };
            assert_eq!(
                check_sequence(&out.clauses, &out.sequence, nu),
                Ok(()),
                "{name} ({what})"
            );
            let ecmp = Options::default().ecmp;
            for k in 0..=nu {
                let a = prefix_assignment(nu, &out.sequence, k);
                let mut st = State::new(&net, &g, &a, ecmp);
                for p in &net.properties {
                    assert!(
                        !st.violated(p),
                        "{name} ({what}): {} violated after {k} updates",
                        net.describe_property(p)
                    );
                }
            }
            eprintln!(
                "{name} ({what}): {} updates, {} rules, {} levels",
                nu,
                out.clauses.len(),
                out.levels.len()
            );
        }
    }
}

#[test]
fn prediction_covers_first_use() {
    let (mut runs, mut equal) = (0usize, 0usize);
    for &(sc, topo, flows, seed) in SMALL.iter() {
        let (name, net) = input(sc, topo, flows, seed);
        let g = Graph::from_network(&net);
        let nu = net.num_updates();
        // Destination -> sources, as the IGP tasks of the pipeline group them (whole graph).
        let mut tasks: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for p in &net.properties {
            if let Target::Router(d) = p.dst {
                tasks.entry(d).or_default().push(p.src);
            }
        }
        let mut scratch = IgpScratch::new();
        let mut dag = LabelDag::new();
        for (&dest, targets) in &mut tasks {
            targets.sort_unstable();
            targets.dedup();
            let allocated = |order: VarOrder, scratch: &mut IgpScratch, dag: &mut LabelDag| {
                let mut ctx = Ctx::new(nu);
                let o = IgpOptions {
                    collect: true,
                    max_nodes: 1 << 25,
                    order,
                    ..IgpOptions::default()
                };
                igp::run(&mut ctx, &g, dest, targets, &o, scratch, dag).unwrap();
                let mut v: Vec<u32> = ctx.vars.allocated().map(|(_, u)| u).collect();
                v.sort_unstable();
                v
            };
            let first = allocated(VarOrder::FirstUse, &mut scratch, &mut dag);
            let boundary = allocated(VarOrder::Boundary, &mut scratch, &mut dag);
            let mut predicted =
                boundary_order(&Ctx::new(nu), &g, dest, targets, &mut scratch).to_vec();
            predicted.sort_unstable();
            for u in &first {
                assert!(
                    predicted.binary_search(u).is_ok(),
                    "{name}, destination {}: update {u} met but not predicted",
                    net.router_name(dest)
                );
                assert!(boundary.binary_search(u).is_ok(), "{name}");
            }
            runs += 1;
            if predicted == first {
                equal += 1;
            } else {
                eprintln!(
                    "{name}, destination {}: {} updates met, {} predicted",
                    net.router_name(dest),
                    first.len(),
                    predicted.len()
                );
            }
        }
    }
    eprintln!("prediction equal to the first-use allocation in {equal} of {runs} runs");
    assert!(runs > 0);
}
