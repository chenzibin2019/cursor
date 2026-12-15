//! The variable order of cover extraction (`Options::cover_order`, design.md, section 8,
//! "Variable order of the extraction") on generated IGP inputs, as `cursor gen` makes them.
//!
//! - `same_synthesis_outcome`: `synthesize` succeeds or fails the same way under
//!   `CoverOrder::Same` and `CoverOrder::Weight`, and each order found passes `check_sequence`
//!   and a concrete walk of its prefixes (test code, linear in the number of updates). Under
//!   `Weight` a minimum number of violations must really be extracted in the weight order, so
//!   that the comparison is not between two identical runs.
//! - `same_violations`: on the inputs of `tests/fallback.rs` whose rule counts differ between
//!   the two orders, `analyze` reports the same unsafe instances under
//!   both, and every instance's clauses describe the same violation: the clauses are rebuilt,
//!   per instance, as an OR of cubes in one fresh manager with update `u` as variable `u`, and
//!   the handles compared.

use std::mem::discriminant;

use cursor_bdd::{Bdd, Manager};
use cursor_core::igp::Graph;
use cursor_core::sym::CoverOrder;
use cursor_core::{analyze, synthesize, Options};
use cursor_model::Network;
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

/// Small inputs, on which nothing is rebuilt, and larger ones on which some violations are.
/// `double-igp ba:50:2` with 50 flows and seed 0 has no safe order.
const INPUTS: [(&str, &str, usize, u64); 11] = [
    ("double-igp", "abilene", 20, 1),
    ("halve-igp", "ba:30:2", 20, 3),
    ("double-igp", "ba:50:2", 20, 1),
    ("double-igp", "ba:50:2", 50, 0),
    ("double-igp", "ba:50:2", 50, 2),
    ("double-igp", "ba:50:2", 50, 3),
    ("halve-igp", "ba:50:2", 20, 0),
    ("halve-igp", "ba:50:2", 50, 1),
    ("double-igp", "ba:100:3", 5, 0),
    ("double-igp", "ba:100:3", 5, 1),
    ("halve-igp", "ba:100:3", 5, 0),
];

fn opts(cover_order: CoverOrder) -> Options {
    Options {
        cover_order,
        ..Options::default()
    }
}

#[test]
fn same_synthesis_outcome() {
    let (mut rebuilt, mut used) = (0u64, 0u64);
    for &(sc, topo, flows, seed) in &INPUTS {
        let (name, net) = input(sc, topo, flows, seed);
        let g = Graph::from_network(&net);
        let nu = net.num_updates();
        let ra = synthesize(&net, &opts(CoverOrder::Same));
        let rb = synthesize(&net, &opts(CoverOrder::Weight));
        match (&ra, &rb) {
            (Ok(_), Ok(_)) => {}
            (Err(ea), Err(eb)) => {
                assert_eq!(
                    discriminant(ea),
                    discriminant(eb),
                    "{name}: {ea:?} / {eb:?}"
                );
            }
            _ => panic!("{name}: the cover orders disagree: {ra:?} / {rb:?}"),
        }
        for (what, r) in [("same", &ra), ("weight", &rb)] {
            let Ok(out) = r else {
                eprintln!("{name} ({what}): {:?}", r.as_ref().err());
                continue;
            };
            assert_eq!(
                check_sequence(&out.clauses, &out.sequence, nu),
                Ok(()),
                "{name} ({what})"
            );
            for k in 0..=nu {
                let a = prefix_assignment(nu, &out.sequence, k);
                let mut st = State::new(&net, &g, &a, true);
                for p in &net.properties {
                    assert!(
                        !st.violated(p),
                        "{name} ({what}): {} violated after {k} updates",
                        net.describe_property(p)
                    );
                }
            }
            if what == "same" {
                assert_eq!(out.stats.cover_rebuilds, 0, "{name}");
            } else {
                rebuilt += out.stats.cover_rebuilds;
                used += out.stats.cover_rebuilds_used;
            }
            eprintln!(
                "{name} ({what}): {} updates, {} rules, {} levels, {} cubes, {} rebuilt, {} used",
                nu,
                out.clauses.len(),
                out.levels.len(),
                out.stats.cubes,
                out.stats.cover_rebuilds,
                out.stats.cover_rebuilds_used
            );
        }
    }
    eprintln!("weight order: {rebuilt} violations rebuilt, {used} extracted in the weight order");
    assert!(used >= 15, "{rebuilt}, {used}");
}

/// The inputs of `tests/fallback.rs` whose rule counts differ between the two orders.
const VIOLATIONS: [(&str, &str, usize, u64); 4] = [
    ("double-igp", "ba:50:2", 20, 3),
    ("double-igp", "ba:50:2", 50, 0),
    ("double-igp", "ba:50:2", 50, 2),
    ("halve-igp", "ba:50:2", 20, 3),
];

/// Per instance (index into `Network::properties`): the OR of its clauses' cubes in `m`, where
/// update `u` is variable `u`, combined pairwise. Instances without a clause are FALSE.
fn violations(m: &mut Manager, db: &ClauseDb, instances: usize) -> Vec<Bdd> {
    let mut cubes: Vec<Vec<Bdd>> = vec![Vec::new(); instances];
    for (lits, prov) in db.iter() {
        let mut cube = Bdd::TRUE;
        for l in lits {
            let x = m.lit(l.update(), l.is_positive());
            cube = m.and(cube, x);
        }
        cubes[prov as usize].push(cube);
    }
    cubes
        .into_iter()
        .map(|mut fs| {
            while fs.len() > 1 {
                fs = fs
                    .chunks(2)
                    .map(|p| if p.len() == 2 { m.or(p[0], p[1]) } else { p[0] })
                    .collect();
            }
            fs.pop().unwrap_or(Bdd::FALSE)
        })
        .collect()
}

#[test]
fn same_violations() {
    let (mut differ, mut used) = (0usize, 0u64);
    for &(sc, topo, flows, seed) in &VIOLATIONS {
        let (name, net) = input(sc, topo, flows, seed);
        let a = analyze(&net, &opts(CoverOrder::Same)).unwrap();
        let b = analyze(&net, &opts(CoverOrder::Weight)).unwrap();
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
        differ += usize::from(a.clauses != b.clauses);
        used += b.stats.cover_rebuilds_used;
        eprintln!(
            "{name}: {} and {} clauses, {} of {} rebuilds used",
            a.clauses.len(),
            b.clauses.len(),
            b.stats.cover_rebuilds_used,
            b.stats.cover_rebuilds
        );
    }
    assert!(differ >= 3 && used >= 10, "{differ}, {used}");
}
