//! The exact fallback on the A-B rules (`cursor_rules::synthesize_ab`, design.md, section 5) on
//! rule sets of generated networks: Abilene and Barabasi-Albert topologies from
//! `cursor-scenarios`, with the parameters `cursor gen` uses, analysed as `cursor synth` does
//! (`analyze_for_synthesis`, then `normalize`). Every input has cyclic stringent rules.
//!
//! Each step of the fallback is reached on some input and asserted through `AbStats`, so that a
//! change in a generator that loses coverage fails here. Orders are checked against the rules and
//! by a concrete walk; on Abilene (14 updates) the verdict is compared with an exhaustive search
//! over all configurations; reported conflicting rules are checked by a search over orders of
//! the updates they involve. With `CURSOR_Z3` naming an SMT solver binary, the verdicts are also
//! compared with that solver on the output of `write_smt2`.
//!
//! The learn search (`AbSearch::Learn`) runs on every input too: the same verdicts, orders
//! checked the same way, and its counters asserted per step (dead ends where the solver runs,
//! proofs where no order exists, no hand-over to the solver).
//!
//! `pipeline_runs_the_fallback` checks the wiring in `cursor_core::synthesize`: on a subset of
//! the inputs the pipeline gives what `synthesize_ab` gives on the same rules, under both
//! searches.

use std::sync::OnceLock;

use cursor_core::igp::Graph;
use cursor_core::{
    analyze_for_synthesis, synthesize, synthesize_with, Error, FallbackStats, Options,
};
use cursor_model::Network;
use cursor_rules::{
    check_sequence, sequence, synthesize_ab, synthesize_ab_tuned, synthesize_levels, write_smt2,
    AbError, AbOptions, AbOrder, AbSearch, AbStats, AbTuning, ClauseDb, Levels,
};
use cursor_scenarios::{generate, topology, Params, Scenario};
use cursor_testkit::brute::{prefix_assignment, safe_order_exists, State};

/// The step of the fallback that settles an input.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Path {
    /// The decomposition leaves no component.
    Decomposition,
    /// Every remaining component is settled by the greedy order.
    Greedy,
    /// The solver runs and finds an order.
    Solver,
    /// No order exists.
    NoOrder,
}

/// One input: `cursor gen <scenario> --topology <topo> --flows <flows> --seed <seed>`
/// (`--primary-prefix --waypoints-only` with `primary`), the expected rule count after
/// `normalize` and the expected path.
struct Input {
    scenario: &'static str,
    topo: &'static str,
    flows: usize,
    seed: u64,
    primary: bool,
    rules: usize,
    path: Path,
}

const fn igp(
    scenario: &'static str,
    topo: &'static str,
    flows: usize,
    seed: u64,
    rules: usize,
    path: Path,
) -> Input {
    Input {
        scenario,
        topo,
        flows,
        seed,
        primary: false,
        rules,
        path,
    }
}

use Path::{Decomposition as D, Greedy as G, NoOrder as X, Solver as S};

const INPUTS: [Input; 24] = [
    igp("double-igp", "abilene", 20, 0, 83, D),
    igp("double-igp", "abilene", 20, 1, 26, G),
    igp("double-igp", "abilene", 20, 4, 84, G),
    igp("double-igp", "abilene", 50, 1, 33, G),
    igp("double-igp", "abilene", 50, 2, 43, G),
    igp("double-igp", "abilene", 50, 0, 65, X),
    igp("double-igp", "abilene", 50, 3, 76, X),
    igp("double-igp", "abilene", 50, 4, 152, X),
    igp("halve-igp", "abilene", 20, 1, 26, G),
    igp("halve-igp", "abilene", 50, 2, 43, S),
    igp("halve-igp", "abilene", 50, 0, 65, X),
    igp("halve-igp", "abilene", 50, 4, 152, X),
    igp("double-igp", "ba:50:2", 20, 0, 32_010, D),
    igp("double-igp", "ba:50:2", 20, 1, 467, D),
    igp("double-igp", "ba:50:2", 20, 2, 728, D),
    igp("double-igp", "ba:50:2", 20, 4, 594, D),
    igp("double-igp", "ba:50:2", 20, 3, 4_013, G),
    igp("double-igp", "ba:50:2", 50, 1, 1_038, S),
    igp("double-igp", "ba:50:2", 50, 0, 40_403, X),
    igp("double-igp", "ba:50:2", 50, 2, 2_569, G),
    igp("double-igp", "ba:50:2", 50, 4, 893, G),
    igp("halve-igp", "ba:50:2", 50, 1, 1_038, S),
    igp("halve-igp", "ba:50:2", 20, 3, 4_013, G),
    Input {
        scenario: "fm2msrr",
        topo: "ba:100:3",
        flows: 1,
        seed: 0,
        primary: true,
        rules: 2_258,
        path: D,
    },
];

/// One analysed input.
struct Case {
    name: String,
    net: Network,
    db: ClauseDb,
    input: &'static Input,
}

/// The inputs, generated and analysed once for all tests of this file.
fn cases() -> &'static [Case] {
    static CASES: OnceLock<Vec<Case>> = OnceLock::new();
    CASES.get_or_init(|| INPUTS.iter().map(build).collect())
}

/// Generates and analyses one input; its stringent rules must be cyclic.
fn build(input: &'static Input) -> Case {
    let name = format!(
        "{} {} flows {} seed {}",
        input.scenario, input.topo, input.flows, input.seed
    );
    let params = Params {
        seed: input.seed,
        flows: input.flows,
        primary_prefix: input.primary,
        waypoints_only: input.primary,
        ..Params::default()
    };
    let topo = topology(input.topo, input.seed).unwrap();
    let sc: Scenario = input.scenario.parse().unwrap();
    let net = Network::from_spec(&generate(sc, &topo, &params).unwrap()).unwrap();
    let an = analyze_for_synthesis(&net, &Options::default())
        .unwrap_or_else(|e| panic!("{name}: {}", e.describe(&net)));
    assert!(an.unsafe_instances.is_empty(), "{name}: unsafe at a corner");
    let mut db = an.clauses;
    db.normalize();
    assert_eq!(db.len(), input.rules, "{name}: rule count");
    assert!(
        synthesize_levels(&db, net.num_updates()).is_err(),
        "{name}: the stringent rules are acyclic"
    );
    Case {
        name,
        net,
        db,
        input,
    }
}

/// The solver search (`AbSearch::Solver`, `cursor synth --fallback-search solver`).
fn solver() -> AbOptions {
    AbOptions {
        search: AbSearch::Solver,
        ..AbOptions::default()
    }
}

/// The learn search with the dead-end budget of `cursor synth`.
fn learn() -> AbOptions {
    AbOptions {
        search: AbSearch::Learn,
        max_dead_ends: Options::default().max_dead_ends,
        ..AbOptions::default()
    }
}

fn stats_of(r: &Result<AbOrder, AbError>) -> AbStats {
    match r {
        Ok(o) => o.stats,
        Err(AbError::Unsatisfiable { stats, .. } | AbError::Budget { stats }) => **stats,
        Err(e) => panic!("unexpected error {e}"),
    }
}

fn path_of(r: &Result<AbOrder, AbError>) -> Path {
    let s = stats_of(r);
    match r {
        Err(AbError::Unsatisfiable { .. }) => X,
        Err(e) => panic!("unexpected error {e}"),
        Ok(_) if s.components == 0 => D,
        Ok(_) if s.solver_components > 0 => S,
        Ok(_) => G,
    }
}

/// Is there an order of the updates involved in the rules `subset` of `db` that satisfies
/// their A-B rules? Dynamic programming over sets of applied updates (rule level, at most 20
/// updates): a set is safe iff no rule has all of `P` applied and none of `N`.
fn rules_have_order(db: &ClauseDb, subset: &[usize]) -> bool {
    let mut ups: Vec<u32> = subset
        .iter()
        .flat_map(|&c| db.clause(c).iter().map(|l| l.update()))
        .collect();
    ups.sort_unstable();
    ups.dedup();
    let k = ups.len();
    assert!(k <= 20, "{k} updates");
    let bit = |u: u32| 1u32 << ups.binary_search(&u).unwrap();
    let rules: Vec<(u32, u32)> = subset
        .iter()
        .map(|&c| {
            let lits = db.clause(c);
            let n = lits
                .iter()
                .filter(|l| l.is_negative())
                .fold(0, |m, l| m | bit(l.update()));
            let p = lits
                .iter()
                .filter(|l| l.is_positive())
                .fold(0, |m, l| m | bit(l.update()));
            (n, p)
        })
        .collect();
    let full = 1usize << k;
    let mut ok = vec![false; full];
    for m in 0..full {
        let s = m as u32;
        if rules.iter().any(|&(n, p)| p & s == p && n & s == 0) {
            continue;
        }
        ok[m] = m == 0 || (0..k).any(|u| m >> u & 1 == 1 && ok[m & !(1 << u)]);
    }
    ok[full - 1]
}

/// Checks a reported set of conflicting rules: it has no order, and when `minimal`, every set
/// with one rule less has one.
fn check_conflict(case: &Case, clauses: &[usize], minimal: bool) {
    assert!(!clauses.is_empty(), "{}", case.name);
    assert!(
        clauses.windows(2).all(|w| w[0] < w[1]),
        "{}: not ascending",
        case.name
    );
    assert!(
        !rules_have_order(&case.db, clauses),
        "{}: the subset has an order",
        case.name
    );
    if minimal {
        for i in 0..clauses.len() {
            let mut fewer = clauses.to_vec();
            fewer.remove(i);
            assert!(
                rules_have_order(&case.db, &fewer),
                "{}: not minimal without rule {}",
                case.name,
                clauses[i]
            );
        }
    }
}

/// The orders a set of levels allows that the tests try: ascending, reversed and rotated
/// inside each level.
fn variants(levels: &Levels) -> Vec<Vec<u32>> {
    let mut out = vec![sequence(levels)];
    for f in [
        (|lv: &mut Vec<u32>| lv.reverse()) as fn(&mut Vec<u32>),
        |lv: &mut Vec<u32>| {
            let k = 1.min(lv.len());
            lv.rotate_left(k)
        },
    ] {
        let mut l = levels.clone();
        l.levels.iter_mut().for_each(f);
        out.push(sequence(&l));
    }
    out
}

/// Every prefix of `seq` is safe for every property, by plain Dijkstra on the concrete
/// configuration.
fn walk(case: &Case, seq: &[u32]) {
    let net = &case.net;
    let g = Graph::from_network(net);
    let nu = net.num_updates();
    let ecmp = Options::default().ecmp;
    for k in 0..=nu {
        let a = prefix_assignment(nu, seq, k);
        let mut st = State::new(net, &g, &a, ecmp);
        for p in &net.properties {
            assert!(
                !st.violated(p),
                "{}: {} violated after {k} updates",
                case.name,
                net.describe_property(p)
            );
        }
    }
}

#[test]
fn every_step_is_reached() {
    let mut seen = [false; 4];
    for case in cases() {
        let n = case.net.num_updates();
        let r = synthesize_ab(&case.db, n, &solver());
        let s = stats_of(&r);
        let path = path_of(&r);
        eprintln!(
            "{}: {path:?}; funnel: {} updates, {} rules -> {} components ({} updates, {} rules) \
             -> {} by the greedy order -> solver on {} ({} updates, {} rules, {} rounds), {} conflicts",
            case.name,
            s.rule_updates,
            s.rules,
            s.components,
            s.component_updates,
            s.component_clauses,
            s.initial_order_valid,
            s.solver_components,
            s.solver_updates,
            s.solver_rules,
            s.solver_rounds,
            s.conflicts
        );
        assert_eq!(path, case.input.path, "{}", case.name);
        assert_eq!(s.rules, case.db.len() as u64, "{}", case.name);
        assert!(s.component_clauses <= s.rules && s.solver_rules <= s.component_clauses);
        assert!(s.component_updates <= s.rule_updates && s.solver_updates <= s.component_updates);
        if path == G {
            assert_eq!(s.initial_order_valid, s.components, "{}", case.name);
        }
        seen[path as usize] = true;
    }
    assert_eq!(seen, [true; 4], "a step of the fallback is not reached");

    // The conflict on Abilene, 50 flows, seed 4: two flows whose waypoint links must each be
    // changed before the other.
    let case = cases()
        .iter()
        .find(|c| c.name == "double-igp abilene flows 50 seed 4")
        .unwrap();
    let Err(AbError::Unsatisfiable {
        clauses, minimal, ..
    }) = synthesize_ab(&case.db, case.net.num_updates(), &solver())
    else {
        panic!("{}: an order", case.name)
    };
    assert!(minimal);
    let mut names: Vec<(String, String)> = clauses
        .iter()
        .map(|&c| {
            let side = |neg: bool| {
                let l = case
                    .db
                    .clause(c)
                    .iter()
                    .find(|l| l.is_negative() == neg)
                    .unwrap();
                case.net.update_name(l.update()).to_string()
            };
            (side(true), side(false))
        })
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            (
                "w-Indianapolis-Atlanta".into(),
                "w-KansasCity-Houston".into()
            ),
            (
                "w-KansasCity-Houston".into(),
                "w-Indianapolis-Atlanta".into()
            ),
        ]
    );
}

/// The learn search on every input, step by step. The decomposition does the same work as under
/// the solver search, and inputs that it or the first greedy order settles get the same levels
/// and counters. The inputs on which the solver search runs the solver need dead ends here and
/// are settled by learning alone; those without an order end with a knot that waits for nothing
/// applied. No input reaches the solver (no hand-over), and some proof needs a learnt rule
/// first, whose premises are unwound into the original rules.
///
/// The dependency graphs explored are the stringent graph, the decomposed graph when the
/// decomposition settled a rule, and one per candidate order: the first, then one per dead end
/// that is not the proof, one per full order that breaks a rule not active yet, and the first
/// order of the mirrored direction.
#[test]
fn learn_search_steps() {
    let mut learnt_before_proof = false;
    for case in cases() {
        let n = case.net.num_updates();
        let r = synthesize_ab(&case.db, n, &learn());
        let t = synthesize_ab(&case.db, n, &solver());
        let (s, st) = (stats_of(&r), stats_of(&t));
        eprintln!(
            "{}: {:?}; {} graphs ({} decomposed, {} candidates; {} under the solver search), \
             {} dead ends, {} learnt rules ({} + {} updates), {} proof rules",
            case.name,
            case.input.path,
            s.graphs(),
            u8::from(s.settled_rules > 0),
            s.candidates,
            st.graphs(),
            s.dead_ends,
            s.learnt_rules,
            s.learnt_a_updates,
            s.learnt_b_updates,
            s.proof_rules
        );
        let decomposition = |s: &AbStats| {
            (
                s.rounds,
                s.components,
                s.component_updates,
                s.component_clauses,
                s.largest_updates,
                s.largest_clauses,
                s.rules,
                s.rule_updates,
                s.settled_rules,
            )
        };
        assert_eq!(decomposition(&s), decomposition(&st), "{}", case.name);
        assert_eq!(
            (
                s.handoffs,
                s.solver_components,
                s.solver_rounds,
                s.conflicts
            ),
            (0, 0, 0, 0),
            "{}",
            case.name
        );
        match case.input.path {
            D | G => {
                assert_eq!(s, st, "{}", case.name);
                assert_eq!(
                    r.as_ref().unwrap().levels,
                    t.as_ref().unwrap().levels,
                    "{}",
                    case.name
                );
            }
            S => {
                assert!(r.is_ok(), "{}", case.name);
                assert!(s.dead_ends > 0 && s.learn_components > 0, "{}", case.name);
                assert!(s.learnt_rules > 0 && s.proof_rules == 0, "{}", case.name);
            }
            X => {
                assert!(
                    matches!(r, Err(AbError::Unsatisfiable { .. })),
                    "{}",
                    case.name
                );
                assert!(s.proof_rules > 0, "{}", case.name);
                learnt_before_proof |= s.learnt_rules > 0;
            }
        }
        let first = u64::from(s.components > 0);
        let proof = u64::from(s.proof_rules > 0);
        assert_eq!(
            s.candidates,
            first + s.dead_ends - proof + s.learn_rounds + u64::from(s.mirrored),
            "{}",
            case.name
        );
        assert_eq!(
            s.graphs(),
            1 + u64::from(s.settled_rules > 0) + s.candidates,
            "{}",
            case.name
        );
    }
    assert!(learnt_before_proof, "no proof needs a learnt rule first");
}

/// Under both searches.
#[test]
fn orders_are_safe() {
    for case in cases() {
        let n = case.net.num_updates();
        for opts in [solver(), learn()] {
            match synthesize_ab(&case.db, n, &opts) {
                Ok(o) => {
                    assert_eq!(o.levels.level_of.len(), n);
                    for seq in variants(&o.levels) {
                        assert_eq!(check_sequence(&case.db, &seq, n), Ok(()), "{}", case.name);
                        walk(case, &seq);
                    }
                }
                Err(AbError::Unsatisfiable {
                    clauses, minimal, ..
                }) => check_conflict(case, &clauses, minimal),
                Err(e) => panic!("{} ({:?}): {e}", case.name, opts.search),
            }
        }
    }
}

/// On Abilene the verdict equals the exhaustive search over all `2^14` configurations, under
/// both searches: the rules lose no order and admit no unsafe one.
#[test]
fn abilene_verdicts_match_the_exhaustive_search() {
    let mut checked = 0;
    for case in cases().iter().filter(|c| c.input.topo == "abilene") {
        let net = &case.net;
        let g = Graph::from_network(net);
        let exists = safe_order_exists(net, &g, Options::default().ecmp);
        for opts in [solver(), learn()] {
            let r = synthesize_ab(&case.db, net.num_updates(), &opts);
            assert_eq!(r.is_ok(), exists, "{} ({:?})", case.name, opts.search);
        }
        checked += 1;
    }
    assert_eq!(checked, 12);
}

/// Each step switched off in turn, and all three: the same verdicts, valid orders, and
/// conflicting rules that have no order. With the decomposition off, the solver runs on whole
/// rule sets. With all three off it needs seconds on the two largest (32,010 and 40,403
/// rules; up to 6 s measured), so they are left out of that setting only.
///
/// With the default solver parameters the generated inputs never reach a restart late enough or
/// a removal of learnt clauses (the first is after 2,000 conflicts). Two more settings combine
/// eager parameters (a restart unit of one conflict, a removal after every conflict, compaction
/// after every removal) with the settings in which the solver has the most conflicts, so that
/// these paths run on realistic rule sets; the test fails if they stop being reached.
#[test]
fn every_setting_gives_the_same_verdict() {
    let base = AbTuning::default();
    let eager = AbTuning {
        restart_unit: 1,
        reduce_first: 1,
        reduce_inc: 1,
        compact_always: true,
        ..base
    };
    // (label, tuning, also on the inputs of more than 10,000 rules, eager parameters)
    let settings = [
        (
            "decompose off",
            AbTuning {
                decompose: false,
                ..base
            },
            true,
            false,
        ),
        (
            "guided off",
            AbTuning {
                guided: false,
                ..base
            },
            true,
            false,
        ),
        (
            "lazy off",
            AbTuning {
                lazy: false,
                ..base
            },
            true,
            false,
        ),
        (
            "lazy batch 1",
            AbTuning {
                lazy_batch: 1,
                ..base
            },
            true,
            false,
        ),
        (
            "all three off",
            AbTuning {
                decompose: false,
                guided: false,
                lazy: false,
                ..base
            },
            false,
            false,
        ),
        (
            "lazy off, eager solver",
            AbTuning {
                lazy: false,
                ..eager
            },
            true,
            true,
        ),
        (
            "all three off, eager solver",
            AbTuning {
                decompose: false,
                guided: false,
                lazy: false,
                ..eager
            },
            false,
            true,
        ),
    ];
    let mut solver_runs = 0;
    let (mut restarts, mut deleted, mut eager_conflicts) = (0u64, 0u64, 0u64);
    for case in cases() {
        let n = case.net.num_updates();
        let want = case.input.path != X;
        for (label, tuning, large, is_eager) in &settings {
            if !large && case.db.len() > 10_000 {
                continue;
            }
            let r = synthesize_ab_tuned(&case.db, n, &solver(), tuning);
            let s = stats_of(&r);
            solver_runs += s.solver_components;
            if *is_eager {
                restarts += s.restarts;
                deleted += s.deleted_clauses;
                eager_conflicts += s.conflicts;
            }
            match r {
                Ok(o) => {
                    assert!(want, "{} ({label}): an order", case.name);
                    let seq = sequence(&o.levels);
                    assert_eq!(
                        check_sequence(&case.db, &seq, n),
                        Ok(()),
                        "{} ({label})",
                        case.name
                    );
                }
                Err(AbError::Unsatisfiable {
                    clauses, minimal, ..
                }) => {
                    assert!(!want, "{} ({label}): no order", case.name);
                    check_conflict(case, &clauses, minimal);
                }
                Err(e) => panic!("{} ({label}): {e}", case.name),
            }
        }
    }
    eprintln!(
        "eager solver parameters: {eager_conflicts} conflicts, {restarts} restarts, \
         {deleted} learnt clauses removed"
    );
    assert!(solver_runs > 0);
    assert!(restarts > 0, "no restart with eager parameters");
    assert!(
        deleted > 0,
        "no learnt clause removed with eager parameters"
    );
}

/// The learn search with the decomposition off (on whole rule sets, up to 40,403 rules), and
/// with one dead end allowed per component, so that the solver takes over from the last
/// candidate order wherever more are needed: the same verdicts, valid orders, and conflicting
/// rules that have no order. The test fails if no input reaches the hand-over.
#[test]
fn learn_search_settings() {
    let capped = AbOptions {
        max_dead_ends: 1,
        ..learn()
    };
    let whole = AbTuning {
        decompose: false,
        ..AbTuning::default()
    };
    let plain = AbTuning {
        learnt_first: false,
        ..AbTuning::default()
    };
    let settings = [
        ("default", learn(), AbTuning::default()),
        ("decompose off", learn(), whole),
        ("one dead end", capped, AbTuning::default()),
        ("learnt first off", learn(), plain),
    ];
    let mut handoffs = 0;
    let mut dead_ends = [0u64; 4];
    for case in cases() {
        let n = case.net.num_updates();
        let want = case.input.path != X;
        for (i, (label, o, tuning)) in settings.iter().enumerate() {
            let r = synthesize_ab_tuned(&case.db, n, o, tuning);
            let s = stats_of(&r);
            if i == 2 {
                handoffs += s.handoffs;
            }
            dead_ends[i] += s.dead_ends;
            eprintln!(
                "{} ({label}): {} dead ends, {} learnt rules, {} hand-overs, {} conflicts",
                case.name, s.dead_ends, s.learnt_rules, s.handoffs, s.conflicts
            );
            match r {
                Ok(o) => {
                    assert!(want, "{} ({label}): an order", case.name);
                    let seq = sequence(&o.levels);
                    assert_eq!(
                        check_sequence(&case.db, &seq, n),
                        Ok(()),
                        "{} ({label})",
                        case.name
                    );
                }
                Err(AbError::Unsatisfiable {
                    clauses, minimal, ..
                }) => {
                    assert!(!want, "{} ({label}): no order", case.name);
                    check_conflict(case, &clauses, minimal);
                }
                Err(e) => panic!("{} ({label}): {e}", case.name),
            }
        }
    }
    assert!(handoffs > 0, "no hand-over with one dead end allowed");
    for ((label, ..), d) in settings.iter().zip(dead_ends) {
        eprintln!("{label}: {d} dead ends in all");
    }
}

/// A corpus input on which the ranking of learnt rules matters: with learnt rules first, the
/// learn search needs fewer dead ends than when it counts them like any other rule; both find
/// an order.
#[test]
fn learnt_first_ranking() {
    static INPUT: Input = igp("halve-igp", "ba:50:2", 50, 10, 3_160, S);
    let case = build(&INPUT);
    let n = case.net.num_updates();
    let mut dead_ends = Vec::new();
    for learnt_first in [true, false] {
        let tuning = AbTuning {
            learnt_first,
            ..AbTuning::default()
        };
        let o = synthesize_ab_tuned(&case.db, n, &learn(), &tuning)
            .unwrap_or_else(|e| panic!("{} (learnt first {learnt_first}): {e}", case.name));
        assert_eq!(check_sequence(&case.db, &sequence(&o.levels), n), Ok(()));
        let s = o.stats;
        assert_eq!((s.handoffs, s.solver_components), (0, 0));
        assert!(s.dead_ends > 0);
        eprintln!(
            "{} (learnt first {learnt_first}): {} dead ends, {} graphs",
            case.name,
            s.dead_ends,
            s.graphs()
        );
        dead_ends.push(s.dead_ends);
    }
    assert!(dead_ends[0] < dead_ends[1], "dead ends {dead_ends:?}");
}

/// The counters of the pipeline equal those of `synthesize_ab`, under the pipeline's names; the
/// learn search's only when it ran.
fn same_counters(name: &str, f: &FallbackStats, s: &AbStats, search: AbSearch) {
    let ours = [
        f.rule_updates,
        u64::from(f.passes),
        u64::from(f.components),
        f.component_updates,
        f.component_rules,
        f.largest_updates,
        f.largest_rules,
        u64::from(f.greedy_components),
        u64::from(f.solver_components),
        f.solver_rounds,
        f.solver_rules,
        f.solver_updates,
        f.decisions,
        f.propagations,
        f.conflicts,
        f.theory_conflicts,
        f.restarts,
        f.learnt_clauses,
        f.deleted_clauses,
        f.graphs,
        u64::from(f.decomposed),
        f.candidates,
    ];
    let theirs = [
        s.rule_updates,
        u64::from(s.rounds),
        u64::from(s.components),
        s.component_updates,
        s.component_clauses,
        s.largest_updates,
        s.largest_clauses,
        u64::from(s.initial_order_valid),
        u64::from(s.solver_components),
        s.solver_rounds,
        s.solver_rules,
        s.solver_updates,
        s.decisions,
        s.propagations,
        s.conflicts,
        s.theory_conflicts,
        s.restarts,
        s.learnt_clauses,
        s.deleted_clauses,
        s.graphs(),
        u64::from(s.settled_rules > 0),
        s.candidates,
    ];
    assert_eq!(ours, theirs, "{name}: counters");
    let learnt = f.learn.map(|l| {
        [
            u64::from(l.learn_components),
            l.dead_ends,
            l.learnt_rules,
            l.learnt_a_updates,
            l.learnt_b_updates,
            l.proof_rules,
            u64::from(l.handoffs),
            l.learn_rounds,
            l.activated_rules,
            u64::from(l.mirrored),
        ]
    });
    let want = (search == AbSearch::Learn).then_some([
        u64::from(s.learn_components),
        s.dead_ends,
        s.learnt_rules,
        s.learnt_a_updates,
        s.learnt_b_updates,
        s.proof_rules,
        u64::from(s.handoffs),
        s.learn_rounds,
        s.activated_rules,
        u64::from(s.mirrored),
    ]);
    assert_eq!(learnt, want, "{name}: counters of the learn search");
}

/// `cursor_core::synthesize` on the Abilene inputs and two `ba:50:2` ones, under both searches:
/// it returns the levels of `synthesize_ab` on the same rules and its counters in
/// `stats.fallback`, or `Error::NoSafeOrder` with the same subset; with `fallback: false` it
/// reports the cycle as before; `synthesize_with` hands out the normalized rules exactly once,
/// also when no order follows.
#[test]
fn pipeline_runs_the_fallback() {
    let picked = |c: &&Case| {
        c.input.topo == "abilene"
            || c.name == "double-igp ba:50:2 flows 50 seed 1"
            || c.name == "double-igp ba:50:2 flows 20 seed 1"
    };
    let (mut ordered, mut none) = (0, 0);
    for case in cases().iter().filter(picked) {
        let (net, n) = (&case.net, case.net.num_updates());
        for (search, ab) in [(AbSearch::Solver, solver()), (AbSearch::Learn, learn())] {
            let name = &format!("{} ({search:?})", case.name);
            let options = Options {
                fallback_search: search,
                ..Options::default()
            };
            let mut calls = 0;
            let r = synthesize_with(net, &options, &mut |db| {
                calls += 1;
                assert_eq!(db, &case.db, "{name}: rules handed to the hook");
            });
            assert_eq!(calls, 1, "{name}");
            match (r, synthesize_ab(&case.db, n, &ab)) {
                (Ok(out), Ok(o)) => {
                    assert_eq!(out.levels, o.levels.levels, "{name}");
                    assert_eq!(out.sequence, sequence(&o.levels), "{name}");
                    assert_eq!(out.clauses, case.db, "{name}");
                    assert_eq!(out.stats.levels, out.levels.len(), "{name}");
                    let f = out.stats.fallback.expect("fallback counters");
                    same_counters(name, &f, &o.stats, search);
                    ordered += 1;
                }
                (
                    Err(Error::NoSafeOrder {
                        clauses,
                        instances,
                        minimal,
                        fallback,
                    }),
                    Err(AbError::Unsatisfiable {
                        clauses: want,
                        minimal: want_minimal,
                        stats,
                    }),
                ) => {
                    let rules: Vec<Vec<_>> =
                        want.iter().map(|&c| case.db.clause(c).to_vec()).collect();
                    let inst: Vec<u32> = want.iter().map(|&c| case.db.provenance(c)).collect();
                    assert_eq!(clauses, rules, "{name}");
                    assert_eq!(instances, inst, "{name}");
                    assert_eq!(minimal, want_minimal, "{name}");
                    same_counters(name, &fallback, &stats, search);
                    let text = Error::NoSafeOrder {
                        clauses,
                        instances,
                        minimal,
                        fallback,
                    }
                    .describe(net)
                    .to_string();
                    assert!(text.starts_with("no update order is safe"), "{text}");
                    none += 1;
                }
                (r, o) => panic!(
                    "{name}: the pipeline gives {:?}, the search {:?}",
                    r.map(|_| ()),
                    o.map(|_| ())
                ),
            }
        }
        let level_based = Options {
            fallback: false,
            ..Options::default()
        };
        let mut calls = 0;
        let r = synthesize_with(net, &level_based, &mut |_| calls += 1);
        assert_eq!(calls, 1, "{}", case.name);
        assert!(
            matches!(r, Err(Error::NoStringentOrder { .. })),
            "{}: {:?}",
            case.name,
            r.map(|_| ())
        );
    }
    eprintln!("pipeline with the fallback: {ordered} orders, {none} without an order");
    assert_eq!((ordered, none), (18, 10));
    // `synthesize` is `synthesize_with` with a hook that does nothing.
    let case = &cases()[0];
    assert_eq!(
        synthesize(&case.net, &Options::default()).map(|o| o.sequence),
        synthesize_with(&case.net, &Options::default(), &mut |_| {}).map(|o| o.sequence)
    );
}

/// With `CURSOR_Z3` naming an SMT solver binary that reads an SMT-LIB 2 file: its verdict on
/// the output of `write_smt2` equals ours on every input.
#[test]
fn verdicts_match_an_external_smt_solver() {
    let Ok(bin) = std::env::var("CURSOR_Z3") else {
        eprintln!("CURSOR_Z3 is not set: the comparison with an external SMT solver is skipped");
        return;
    };
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("fallback-smt2");
    std::fs::create_dir_all(&dir).unwrap();
    let (mut sat, mut unsat) = (0, 0);
    for (i, case) in cases().iter().enumerate() {
        let net = &case.net;
        let n = net.num_updates();
        let path = dir.join(format!("input{i}.smt2"));
        let mut f = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
        write_smt2(&case.db, n, &|u| net.update_name(u).to_string(), &mut f).unwrap();
        drop(f);
        let out = std::process::Command::new(&bin)
            .arg(&path)
            .output()
            .unwrap();
        let verdict = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let ours = synthesize_ab(&case.db, n, &solver()).is_ok();
        match verdict.as_str() {
            "sat" => sat += 1,
            "unsat" => unsat += 1,
            v => panic!("{}: the external solver said {v:?}", case.name),
        }
        assert_eq!(verdict == "sat", ours, "{}", case.name);
    }
    eprintln!(
        "external SMT solver agrees on {} inputs: {sat} sat, {unsat} unsat",
        sat + unsat
    );
}
