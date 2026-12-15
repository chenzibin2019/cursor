//! Tests of the exact synthesis on the A-B rules (design.md, section 5) on fixed hand-written
//! cases: levels from an order, input handling and the SMT-LIB export. The search itself is
//! tested on rule sets of generated networks in `cursor-testkit/tests/fallback.rs`.

use cursor_rules::*;

fn opts() -> AbOptions {
    AbOptions::default()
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

#[test]
fn input_handling() {
    let mut db = ClauseDb::new();
    db.push(&[Lit::pos(0), Lit::neg(1)], 0);
    db.push(&[Lit::pos(0), Lit::pos(1)], 1);
    assert_eq!(
        synthesize_ab(&db, 2, &opts()),
        Err(AbError::Malformed { clause: 1 })
    );
    let mut db = ClauseDb::new();
    db.push(&[], 0);
    assert_eq!(
        synthesize_ab(&db, 2, &opts()),
        Err(AbError::Malformed { clause: 0 })
    );
    let mut db = ClauseDb::new();
    db.push(&[Lit::pos(0), Lit::neg(5)], 0);
    assert_eq!(
        synthesize_ab(&db, 2, &opts()),
        Err(AbError::UpdateOutOfRange {
            clause: 0,
            update: 5
        })
    );
    // No updates, no clauses, contradictory clauses only.
    let db = ClauseDb::new();
    assert_eq!(
        synthesize_ab(&db, 0, &opts()).unwrap().levels,
        Levels::default()
    );
    assert_eq!(
        synthesize_ab(&db, 3, &opts()).unwrap().levels.levels,
        vec![vec![0, 1, 2]]
    );
    let mut db = ClauseDb::new();
    db.push(&[Lit::pos(0), Lit::neg(0), Lit::neg(1)], 0);
    assert_eq!(
        synthesize_ab(&db, 2, &opts()).unwrap().levels.levels,
        vec![vec![0, 1]]
    );
    // The brief's example: `c` first dead-ends, `a, b, c` works.
    let mut db = ClauseDb::new();
    db.push(&[Lit::neg(0), Lit::pos(1)], 0);
    db.push(&[Lit::neg(1), Lit::pos(0), Lit::pos(2)], 1);
    let o = synthesize_ab(&db, 3, &opts()).unwrap();
    assert_eq!(sequence(&o.levels), vec![0, 1, 2]);
    assert!(synthesize_levels(&db, 3).is_err());
    let e = AbError::Unsatisfiable {
        clauses: vec![0, 3],
        minimal: true,
        stats: AbStats::default(),
    };
    assert_eq!(
        e.to_string(),
        "no order satisfies the A-B rules; these 2 rules already conflict: 0 3"
    );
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
; A-B rules of a clause database (Eq. ab_smt): x<i> is the position of update i in
; the order, and each rule asks that some update of N comes before some update of P.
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
