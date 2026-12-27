//! Tests of the exact synthesis on the A-B rules (design.md, section 5) on fixed hand-written
//! cases: levels from an order, input handling, the learn search on hand-traced rule sets and
//! the SMT-LIB export. The search itself is tested on rule sets of generated networks in
//! `cursor-testkit/tests/fallback.rs`.

use cursor_rules::*;

/// The solver search (`AbSearch::Solver`).
fn solver() -> AbOptions {
    AbOptions {
        search: AbSearch::Solver,
        ..AbOptions::default()
    }
}

fn learn() -> AbOptions {
    AbOptions {
        search: AbSearch::Learn,
        ..AbOptions::default()
    }
}

/// Adds the rule "one of `n` before the last of `p`" (`n` negative, `p` positive).
fn rule(db: &mut ClauseDb, n: &[u32], p: &[u32]) {
    let lits: Vec<Lit> = n
        .iter()
        .map(|&u| Lit::neg(u))
        .chain(p.iter().map(|&u| Lit::pos(u)))
        .collect();
    db.push(&lits, db.len() as u32);
}

/// The valid orders of `0..n` under `db`, by trying every permutation.
fn valid_orders(db: &ClauseDb, n: usize) -> Vec<Vec<u32>> {
    permutations(n)
        .into_iter()
        .filter(|p| check_sequence(db, p, n).is_ok())
        .collect()
}

#[test]
fn levels_from_order_cases() {
    // The three cases on one clause N = {0, 1}, P = {2, 3}.
    let mut db = ClauseDb::new();
    db.push(&[Lit::neg(0), Lit::neg(1), Lit::pos(2), Lit::pos(3)], 0);
    // 0 before all of P: 0 -> {2, 3}; 1 is free.
    let l = levels_from_order(&db, &[0, 2, 1, 3], 4).unwrap();
    assert_eq!(l.levels, vec![vec![0], vec![1, 2, 3]]);
    // No N before all of P, 3 after all of N: {0, 1} -> 3.
    let l = levels_from_order(&db, &[2, 0, 1, 3], 4).unwrap();
    assert_eq!(l.levels, vec![vec![0, 1], vec![2, 3]]);
    // Neither: the earliest N before the latest P, 0 -> 3.
    let l = levels_from_order(&db, &[2, 0, 3, 1], 4).unwrap();
    assert_eq!(l.levels, vec![vec![0], vec![1, 2, 3]]);
    assert_eq!(l.level_of, vec![2, 1, 1, 1]);
    assert_eq!(
        levels_from_order(&db, &[2, 3, 0, 1], 4),
        Err(CheckError::Violated { clause: 0 })
    );
    assert_eq!(
        levels_from_order(&db, &[0, 1, 2], 4),
        Err(CheckError::NotAPermutation)
    );

    // A cyclic pair plus a chain and a contradictory clause, over every permutation: the
    // levels exist exactly for the valid orders, and every order inside them is valid.
    let mut db = ClauseDb::new();
    db.push(&[Lit::neg(0), Lit::pos(1), Lit::pos(2)], 0);
    db.push(&[Lit::neg(1), Lit::neg(2), Lit::pos(0)], 1);
    db.push(&[Lit::neg(2), Lit::pos(3)], 2);
    db.push(&[Lit::neg(3), Lit::pos(3), Lit::pos(4)], 3);
    let mut valid = 0;
    for p in permutations(5) {
        let res = levels_from_order(&db, &p, 5);
        match check_sequence(&db, &p, 5) {
            Err(e) => assert_eq!(res, Err(e)),
            Ok(()) => {
                valid += 1;
                let l = res.expect("a valid order has levels");
                let mut s = l.clone();
                for lv in &mut s.levels {
                    lv.reverse();
                }
                assert_eq!(check_sequence(&db, &sequence(&l), 5), Ok(()));
                assert_eq!(check_sequence(&db, &sequence(&s), 5), Ok(()));
            }
        }
    }
    assert!(valid > 0 && valid < 120, "{valid}");

    // An order that respects every stringent rule gives the levels of `synthesize_levels`.
    let mut db = ClauseDb::new();
    db.push(&[Lit::neg(0), Lit::pos(1), Lit::pos(2)], 0);
    db.push(&[Lit::neg(1), Lit::neg(3), Lit::pos(2)], 1);
    let l = levels_from_order(&db, &[3, 0, 1, 2], 4).unwrap();
    assert_eq!(Ok(l), synthesize_levels(&db, 4));
}

fn permutations(n: usize) -> Vec<Vec<u32>> {
    let mut out = Vec::new();
    let mut p: Vec<u32> = (0..n as u32).collect();
    // Heap's algorithm, iterative.
    let mut c = vec![0usize; n];
    out.push(p.clone());
    let mut i = 0;
    while i < n {
        if c[i] < i {
            if i % 2 == 0 {
                p.swap(0, i);
            } else {
                p.swap(c[i], i);
            }
            out.push(p.clone());
            c[i] += 1;
            i = 0;
        } else {
            c[i] = 0;
            i += 1;
        }
    }
    out
}

/// The same under both searches: no search runs on these, or the greedy order settles them.
#[test]
fn input_handling() {
    for opts in [solver(), learn()] {
        let mut db = ClauseDb::new();
        db.push(&[Lit::pos(0), Lit::neg(1)], 0);
        db.push(&[Lit::pos(0), Lit::pos(1)], 1);
        assert_eq!(
            synthesize_ab(&db, 2, &opts),
            Err(AbError::Malformed { clause: 1 })
        );
        let mut db = ClauseDb::new();
        db.push(&[], 0);
        assert_eq!(
            synthesize_ab(&db, 2, &opts),
            Err(AbError::Malformed { clause: 0 })
        );
        let mut db = ClauseDb::new();
        db.push(&[Lit::pos(0), Lit::neg(5)], 0);
        assert_eq!(
            synthesize_ab(&db, 2, &opts),
            Err(AbError::UpdateOutOfRange {
                clause: 0,
                update: 5
            })
        );
        // No updates, no clauses, contradictory clauses only.
        let db = ClauseDb::new();
        assert_eq!(
            synthesize_ab(&db, 0, &opts).unwrap().levels,
            Levels::default()
        );
        assert_eq!(
            synthesize_ab(&db, 3, &opts).unwrap().levels.levels,
            vec![vec![0, 1, 2]]
        );
        let mut db = ClauseDb::new();
        db.push(&[Lit::pos(0), Lit::neg(0), Lit::neg(1)], 0);
        assert_eq!(
            synthesize_ab(&db, 2, &opts).unwrap().levels.levels,
            vec![vec![0, 1]]
        );
        // The brief's example: `c` first dead-ends, `a, b, c` works.
        let mut db = ClauseDb::new();
        db.push(&[Lit::neg(0), Lit::pos(1)], 0);
        db.push(&[Lit::neg(1), Lit::pos(0), Lit::pos(2)], 1);
        let o = synthesize_ab(&db, 3, &opts).unwrap();
        assert_eq!(sequence(&o.levels), vec![0, 1, 2]);
        assert!(synthesize_levels(&db, 3).is_err());
        let e = AbError::Unsatisfiable {
            clauses: vec![0, 3],
            minimal: true,
            stats: Box::default(),
        };
        assert_eq!(
            e.to_string(),
            "no order satisfies the A-B rules; these 2 rules already conflict: 0 3"
        );
    }
}

/// The learn search (`AbSearch::Learn`) on hand-traced rule sets, each one strongly connected
/// component of the stringent graph (the decomposition settles no rule). The dependency graphs
/// explored (`AbStats::graphs`) are the stringent graph plus one per candidate order: the first,
/// one after each dead end that is not the proof, and one after each round (a full order that
/// breaks a rule not active yet).
#[test]
fn learn_search_cases() {
    // (dead ends, learnt rules, their N updates, their P updates, proof rules, candidates)
    let learnt = |s: &AbStats| {
        (
            s.dead_ends,
            s.learnt_rules,
            s.learnt_a_updates,
            s.learnt_b_updates,
            s.proof_rules,
            s.candidates,
        )
    };

    // Two rules that wait for each other: at the first dead end, 0 and 1 form a knot whose
    // blockers have no other P update, so it waits for nothing applied: the proof, after one
    // candidate (2 graphs).
    let mut db = ClauseDb::new();
    rule(&mut db, &[0], &[1]);
    rule(&mut db, &[1], &[0]);
    let Err(AbError::Unsatisfiable {
        clauses,
        minimal,
        stats,
    }) = synthesize_ab(&db, 2, &learn())
    else {
        panic!("an order")
    };
    assert_eq!((clauses, minimal), (vec![0, 1], true));
    assert_eq!(learnt(&stats), (1, 0, 0, 0, 2, 1));
    assert_eq!((stats.settled_rules, stats.graphs()), (0, 2));

    // One dead end, then the order. The loop applies 1; then 0 waits for one of {2, 3} (rule
    // 0), 2 for 3 (rule 2) and 3 for 0 (rule 1). The knot {0, 2, 3} gives the rule "one of
    // {0, 2, 3} before the last of {1}" (1 is the other P update of rule 0), with which the
    // loop, back at the start, finds the only valid order (rule 3 is not active, and the order
    // keeps it). 3 graphs: the stringent one and two candidates.
    let mut db = ClauseDb::new();
    rule(&mut db, &[2, 3], &[0, 1]);
    rule(&mut db, &[0], &[3]);
    rule(&mut db, &[3], &[2]);
    rule(&mut db, &[1], &[0, 2]);
    assert_eq!(valid_orders(&db, 4), [vec![0, 3, 1, 2]]);
    let o = synthesize_ab(&db, 4, &learn()).unwrap();
    assert_eq!(sequence(&o.levels), [0, 3, 1, 2]);
    let s = o.stats;
    assert_eq!(learnt(&s), (1, 1, 3, 1, 0, 2));
    assert_eq!(
        (
            s.components,
            s.settled_rules,
            s.initial_order_valid,
            s.learn_components,
            s.solver_components,
            s.handoffs,
            s.graphs()
        ),
        (1, 0, 0, 1, 0, 0, 3)
    );
    assert_eq!(synthesize_ab(&db, 4, &solver()).unwrap().levels, o.levels);
    // With one dead end allowed, the solver takes over from the stuck candidate (1, then the
    // rest ascending) and finds the same order; nothing learnt is handed over.
    let capped = AbOptions {
        max_dead_ends: 1,
        ..learn()
    };
    let o = synthesize_ab(&db, 4, &capped).unwrap();
    assert_eq!(sequence(&o.levels), [0, 3, 1, 2]);
    let s = o.stats;
    assert_eq!(
        (
            s.handoffs,
            s.dead_ends,
            s.learnt_rules,
            s.learn_components,
            s.solver_components
        ),
        (1, 1, 0, 0, 1)
    );
    assert!(s.solver_rounds > 0);

    // Three dead ends and a round, then the proof. The greedy order applies 0 and is stuck: the
    // search goes on with the rules that block it there (1 and 2), and the knot {1, 2} learns
    // "one of {1, 2} before the last of {0}". From the start the loop applies 1, 2, 0, an order
    // that breaks rule 0, which joins the active rules (a round); back to before 2, after 1, the
    // knot {0, 2} learns "one of {0, 2} before the last of {1}". From the start every update is
    // blocked, and the knot {0, 1, 2} waits for nothing applied. Its blockers are the two learnt
    // rules and rule 0; unwound, rules 0, 1 and 2. 5 graphs: the stringent one and four
    // candidates (the first, one per dead end but the proof, and the round).
    let mut db = ClauseDb::new();
    rule(&mut db, &[0], &[2]);
    rule(&mut db, &[2], &[0, 1]);
    rule(&mut db, &[1], &[2]);
    assert!(valid_orders(&db, 3).is_empty());
    let Err(AbError::Unsatisfiable {
        clauses,
        minimal,
        stats,
    }) = synthesize_ab(&db, 3, &learn())
    else {
        panic!("an order")
    };
    assert_eq!((clauses, minimal), (vec![0, 1, 2], true));
    assert_eq!(learnt(&stats), (3, 2, 4, 2, 3, 4));
    assert_eq!(
        (stats.handoffs, stats.learn_rounds, stats.graphs()),
        (0, 1, 5)
    );
    // Handed to the solver after the first dead end: the same rules, also minimal.
    let Err(AbError::Unsatisfiable {
        clauses,
        minimal,
        stats,
    }) = synthesize_ab(&db, 3, &capped)
    else {
        panic!("an order")
    };
    assert_eq!((clauses, minimal), (vec![0, 1, 2], true));
    assert_eq!(
        (stats.handoffs, stats.dead_ends, stats.proof_rules),
        (1, 1, 0)
    );
    // A proof at the last dead end allowed is still a proof: no hand-over.
    let mut db = ClauseDb::new();
    rule(&mut db, &[0], &[1]);
    rule(&mut db, &[1], &[0]);
    let Err(AbError::Unsatisfiable { stats, .. }) = synthesize_ab(&db, 2, &capped) else {
        panic!("an order")
    };
    assert_eq!(
        (stats.handoffs, stats.dead_ends, stats.proof_rules),
        (0, 1, 2)
    );

    // a1 = 0, a2 = 1, b1 = 2, b2 = 3: "one of {a1, a2} before the last of {b1, b2}", "b1 before
    // a1" and "b2 before a2". Valid orders exist, but in none of them does an update of
    // {a1, a2} come before all of {b1, b2}: a search restricted to that form of the first rule
    // would find no order. The greedy order b1, a1, b2, a2 is valid at once (2 graphs), and the
    // levels keep the first rule as the single pair a1 -> b2.
    let mut db = ClauseDb::new();
    rule(&mut db, &[0, 1], &[2, 3]);
    rule(&mut db, &[2], &[0]);
    rule(&mut db, &[3], &[1]);
    let valid = valid_orders(&db, 4);
    assert!(!valid.is_empty());
    for p in &valid {
        let pos = |u: u32| p.iter().position(|&v| v == u).unwrap();
        assert!(pos(0).min(pos(1)) > pos(2).min(pos(3)), "{p:?}");
    }
    for opts in [solver(), learn()] {
        let o = synthesize_ab(&db, 4, &opts).unwrap();
        assert_eq!(o.levels.levels, [[2], [0], [3], [1]]);
        assert_eq!(
            (
                o.stats.dead_ends,
                o.stats.initial_order_valid,
                o.stats.graphs()
            ),
            (0, 1, 2)
        );
    }
}

#[test]
fn smt2_golden() {
    let mut db = ClauseDb::new();
    db.push(
        &[
            Lit::pos(9),
            Lit::neg(5),
            Lit::pos(7),
            Lit::neg(3),
            Lit::neg(3),
        ],
        0,
    );
    db.push(&[Lit::pos(2), Lit::neg(2), Lit::neg(4)], 1); // contradictory: skipped
    db.push(&[Lit::pos(0), Lit::neg(1)], 2);
    let name = |u: u32| {
        if u == 5 {
            "r5:\nweight".to_string()
        } else {
            format!("u{u}")
        }
    };
    let mut out = Vec::new();
    write_smt2(&db, 10, &name, &mut out).unwrap();
    let want = "\
; A-B rules as an order problem: x<i> is the position of update i in the order,
; and each rule asks that some update of N comes before some update of P.
; updates declared: 6
; rules: 2
(set-logic QF_IDL)
(declare-const x0 Int) ; u0
(declare-const x1 Int) ; u1
(declare-const x3 Int) ; u3
(declare-const x5 Int) ; r5: weight
(declare-const x7 Int) ; u7
(declare-const x9 Int) ; u9
(assert (or (< x3 x7) (< x3 x9) (< x5 x7) (< x5 x9)))
(assert (< x1 x0))
(check-sat)
";
    assert_eq!(String::from_utf8(out).unwrap(), want);

    let mut bad = ClauseDb::new();
    bad.push(&[Lit::pos(0), Lit::pos(1)], 0);
    let mut out = Vec::new();
    let e = write_smt2(&bad, 2, &name, &mut out).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
    assert!(out.is_empty());
    let mut bad = ClauseDb::new();
    bad.push(&[Lit::pos(0), Lit::neg(4)], 0);
    let e = write_smt2(&bad, 2, &name, &mut Vec::new()).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
}
