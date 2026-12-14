//! Exhaustive and golden tests for the clause database and synthesis (design.md, section 5).

use cursor_rules::*;

/// SplitMix64, so the random instances are reproducible.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn coin(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

fn permutations(n: usize) -> Vec<Vec<u32>> {
    fn rec(cur: &mut Vec<u32>, used: &mut [bool], out: &mut Vec<Vec<u32>>) {
        if cur.len() == used.len() {
            out.push(cur.clone());
            return;
        }
        for u in 0..used.len() {
            if !used[u] {
                used[u] = true;
                cur.push(u as u32);
                rec(cur, used, out);
                cur.pop();
                used[u] = false;
            }
        }
    }
    let mut out = Vec::new();
    rec(&mut Vec::new(), &mut vec![false; n], &mut out);
    out
}

/// The definition: some prefix of `perm` (including the empty one and the whole sequence) is a
/// state in which all positive and no negative literals of a clause hold.
fn accepted_by_definition(db: &ClauseDb, perm: &[u32]) -> bool {
    let mut applied = 0u64;
    for k in 0..=perm.len() {
        if k > 0 {
            applied |= 1 << perm[k - 1];
        }
        for (c, _) in db.iter() {
            let true_here = c.iter().all(|l| {
                let a = applied >> l.update() & 1 == 1;
                a == l.is_positive()
            });
            if true_here {
                return false;
            }
        }
    }
    true
}

fn contradictory(c: &[Lit]) -> bool {
    c.iter().any(|l| c.contains(&l.negated()))
}

/// Every update of `N` before every update of `P`, for every clause that can be true.
fn respects_stringent(db: &ClauseDb, perm: &[u32]) -> bool {
    let mut pos = vec![0usize; perm.len()];
    for (i, &u) in perm.iter().enumerate() {
        pos[u as usize] = i;
    }
    db.iter().all(|(c, _)| {
        contradictory(c)
            || c.iter().filter(|l| l.is_negative()).all(|n| {
                c.iter()
                    .filter(|l| l.is_positive())
                    .all(|p| pos[n.update() as usize] < pos[p.update() as usize])
            })
    })
}

/// A random clause set over `n` updates. With `well_formed`, every clause has a positive and a
/// negative literal; otherwise anything goes, including repeated and contradictory literals.
fn random_db(rng: &mut Rng, n: usize, m: usize, well_formed: bool) -> ClauseDb {
    let mut db = ClauseDb::new();
    let mut c = Vec::new();
    for i in 0..m {
        c.clear();
        let len = 1 + rng.below(n.min(4));
        for _ in 0..len {
            c.push(Lit::new(rng.below(n) as u32, rng.coin(50)));
        }
        if well_formed {
            // Distinct updates, at least one of each polarity (needs two updates).
            c.sort_by_key(|l| l.update());
            c.dedup_by_key(|l| l.update());
            if c.len() < 2 {
                let other = (c[0].update() + 1 + rng.below(n - 1) as u32) % n as u32;
                c.push(Lit::pos(other));
            }
            let k = c.len();
            c[0] = Lit::neg(c[0].update());
            c[k - 1] = Lit::pos(c[k - 1].update());
            // Shuffle so that polarity is not tied to update order.
            for j in (1..k).rev() {
                c.swap(j, rng.below(j + 1));
            }
            if rng.coin(50) {
                let (a, b) = (c[0].update(), c[k - 1].update());
                c[0] = Lit::new(b, c[0].is_positive());
                c[k - 1] = Lit::new(a, c[k - 1].is_positive());
            }
        }
        db.push(&c, i as u32);
    }
    db
}

// ---------------------------------------------------------------------------------------------
// Exhaustive permutation tests (n <= 7)

#[test]
fn check_sequence_agrees_with_the_definition() {
    let mut rng = Rng(1);
    for n in 1..=7usize {
        let perms = permutations(n);
        for _ in 0..40 {
            let m = rng.below(6);
            let db = random_db(&mut rng, n, m, false);
            for p in &perms {
                let want = accepted_by_definition(&db, p);
                let got = check_sequence(&db, p, n);
                assert_eq!(got.is_ok(), want, "db {db:?} perm {p:?}");
                if let Err(e) = got {
                    let CheckError::Violated { clause } = e else {
                        panic!("{e:?}")
                    };
                    let mut one = ClauseDb::new();
                    one.push(db.clause(clause), 0);
                    assert!(!accepted_by_definition(&one, p));
                }
            }
        }
    }
}

#[test]
fn normalize_does_not_change_accepted_permutations() {
    let mut rng = Rng(2);
    for n in 1..=7usize {
        let perms = permutations(n);
        for _ in 0..40 {
            let m = rng.below(12);
            let well_formed = n >= 2 && rng.coin(50);
            let db = random_db(&mut rng, n, m, well_formed);
            let mut norm = db.clone();
            let stats = norm.normalize();
            assert_eq!(stats.input, db.len());
            assert_eq!(
                stats.output,
                stats.input - stats.contradictory - stats.duplicates - stats.subsumed
            );
            assert_eq!(stats.output, norm.len());
            for p in &perms {
                assert_eq!(
                    check_sequence(&db, p, n).is_ok(),
                    check_sequence(&norm, p, n).is_ok(),
                    "db {db:?} norm {norm:?} perm {p:?}"
                );
            }
            // Idempotent.
            let mut again = norm.clone();
            let s2 = again.normalize();
            assert_eq!(again, norm);
            assert_eq!(s2.output, s2.input);
        }
    }
}

#[test]
fn synthesis_is_sound_and_cycles_are_real() {
    let mut rng = Rng(3);
    let (mut ok, mut cyclic) = (0, 0);
    for n in 2..=7usize {
        let perms = permutations(n);
        for _ in 0..60 {
            let m = rng.below(2 * n);
            let mut db = random_db(&mut rng, n, m, true);
            if rng.coin(50) {
                db.normalize();
            }
            match synthesize_levels(&db, n) {
                Ok(levels) => {
                    ok += 1;
                    let seq = sequence(&levels);
                    assert_eq!(check_sequence(&db, &seq, n), Ok(()), "{db:?} {levels:?}");
                    assert!(respects_stringent(&db, &seq));
                    // Level structure.
                    assert_eq!(levels.level_of.len(), n);
                    let top = levels.levels.len() as u32;
                    for (i, lv) in levels.levels.iter().enumerate() {
                        assert!(!lv.is_empty());
                        assert!(lv.windows(2).all(|w| w[0] < w[1]));
                        for &u in lv {
                            assert_eq!(levels.level_of[u as usize], top - i as u32);
                        }
                    }
                    for (c, _) in db.iter() {
                        for a in c.iter().filter(|l| l.is_negative()) {
                            for b in c.iter().filter(|l| l.is_positive()) {
                                assert!(
                                    levels.level_of[a.update() as usize]
                                        > levels.level_of[b.update() as usize]
                                );
                            }
                        }
                    }
                    // Every order of the stringent graph satisfies the A-B rules.
                    for p in &perms {
                        if respects_stringent(&db, p) {
                            assert!(check_sequence(&db, p, n).is_ok());
                            assert!(accepted_by_definition(&db, p));
                        }
                    }
                }
                Err(SynthError::Cycle { updates, clauses }) => {
                    cyclic += 1;
                    assert!(!updates.is_empty());
                    assert_eq!(updates.len(), clauses.len());
                    assert_eq!(updates[0], *updates.iter().min().unwrap());
                    for i in 0..updates.len() {
                        let c = db.clause(clauses[i]);
                        let next = updates[(i + 1) % updates.len()];
                        assert!(c.contains(&Lit::neg(updates[i])), "{db:?}");
                        assert!(c.contains(&Lit::pos(next)), "{db:?}");
                    }
                    for p in &perms {
                        assert!(!respects_stringent(&db, p));
                    }
                }
                Err(e) => panic!("unexpected {e:?} for {db:?}"),
            }
        }
    }
    assert!(ok > 20 && cyclic > 20, "ok {ok}, cyclic {cyclic}");
}

// ---------------------------------------------------------------------------------------------
// Normalization against a naive reference

fn naive_normalize(db: &ClauseDb) -> Vec<(Vec<Lit>, u32)> {
    let mut v: Vec<(Vec<Lit>, u32)> = db
        .iter()
        .map(|(c, p)| {
            let mut c = c.to_vec();
            c.sort();
            c.dedup();
            (c, p)
        })
        .filter(|(c, _)| !contradictory(c))
        .collect();
    v.sort_by(|a, b| (a.0.len(), &a.0, a.1).cmp(&(b.0.len(), &b.0, b.1)));
    v.dedup_by(|b, a| a.0 == b.0);
    let keep: Vec<bool> = (0..v.len())
        .map(|i| {
            !(0..v.len()).any(|j| {
                j != i && v[j].0.len() < v[i].0.len() && v[j].0.iter().all(|l| v[i].0.contains(l))
            })
        })
        .collect();
    v.into_iter()
        .zip(keep)
        .filter(|(_, k)| *k)
        .map(|(x, _)| x)
        .collect()
}

fn contents(db: &ClauseDb) -> Vec<(Vec<Lit>, u32)> {
    db.iter().map(|(c, p)| (c.to_vec(), p)).collect()
}

#[test]
fn normalize_matches_naive_reference() {
    let mut rng = Rng(4);
    for round in 0..60 {
        let n = 3 + rng.below(20);
        let m = rng.below(400);
        let mut db = ClauseDb::new();
        for i in 0..m {
            let len = 1 + rng.below(6);
            let c: Vec<Lit> = (0..len)
                .map(|_| Lit::new(rng.below(n) as u32, rng.coin(50)))
                .collect();
            // Repeated provenance ids too, so the "smallest provenance" rule is exercised.
            db.push(&c, (rng.below(m.max(1) * 2) + i % 3) as u32);
        }
        let want = naive_normalize(&db);
        let mut got = db.clone();
        let stats = got.normalize();
        assert_eq!(contents(&got), want, "round {round}");
        assert_eq!(stats.output, want.len());
    }
}

#[test]
fn normalize_is_independent_of_insertion_order() {
    let mut rng = Rng(5);
    for _ in 0..20 {
        let db = random_db(&mut rng, 30, 500, false);
        let mut items = contents(&db);
        for j in (1..items.len()).rev() {
            items.swap(j, rng.below(j + 1));
        }
        let mut shuffled = ClauseDb::new();
        for (c, p) in &items {
            let mut c = c.clone();
            c.reverse();
            shuffled.push(&c, *p);
        }
        let mut a = db.clone();
        a.normalize();
        shuffled.normalize();
        assert_eq!(a, shuffled);
    }
}

#[test]
fn normalize_details() {
    let p = Lit::pos;
    let n = Lit::neg;
    let mut db = ClauseDb::new();
    db.push(&[p(3), n(1), p(3)], 7); // repeated literal
    db.push(&[n(1), p(3)], 4); // duplicate with smaller provenance
    db.push(&[p(2), n(2), n(5)], 0); // contradictory
    db.push(&[n(1), p(3), p(4)], 1); // superset of the first
    db.push(&[p(0), n(9)], 9);
    let stats = db.normalize();
    assert_eq!(
        stats,
        NormalizeStats {
            input: 5,
            contradictory: 1,
            duplicates: 1,
            subsumed: 1,
            output: 2
        }
    );
    assert_eq!(
        contents(&db),
        vec![(vec![p(0), n(9)], 9), (vec![n(1), p(3)], 4)]
    );
    // Literals are ordered by update, positive first.
    assert_eq!(db.clause(1), &[n(1), p(3)]);

    // The empty clause is true everywhere and subsumes everything.
    let mut db = ClauseDb::new();
    db.push(&[p(1), n(0)], 0);
    db.push(&[], 5);
    db.push(&[p(2)], 1);
    let stats = db.normalize();
    assert_eq!(stats.subsumed, 2);
    assert_eq!(contents(&db), vec![(vec![], 5)]);

    let mut empty = ClauseDb::new();
    assert_eq!(empty.normalize().output, 0);
}

#[test]
fn push_append_and_accessors() {
    let mut a = ClauseDb::with_capacity(4, 8);
    assert!(a.is_empty());
    a.push(&[Lit::pos(1), Lit::neg(0)], 3);
    let mut b = ClauseDb::new();
    b.push(&[Lit::neg(2)], 8);
    b.push(&[Lit::pos(2), Lit::pos(4), Lit::neg(0)], 9);
    a.append(&b);
    assert_eq!(a.len(), 3);
    assert_eq!(a.num_lits(), 6);
    assert_eq!(a.clause(0), &[Lit::pos(1), Lit::neg(0)]);
    assert_eq!(a.clause(1), &[Lit::neg(2)]);
    assert_eq!(a.clause(2), &[Lit::pos(2), Lit::pos(4), Lit::neg(0)]);
    assert_eq!(
        (a.provenance(0), a.provenance(1), a.provenance(2)),
        (3, 8, 9)
    );
    a.clear();
    assert!(a.is_empty());
    assert_eq!(a, ClauseDb::new());
}

// ---------------------------------------------------------------------------------------------
// Synthesis details

#[test]
fn malformed_and_out_of_range() {
    let mut db = ClauseDb::new();
    db.push(&[Lit::pos(0), Lit::neg(1)], 0);
    db.push(&[Lit::pos(0), Lit::pos(1)], 1);
    assert_eq!(
        synthesize_levels(&db, 2),
        Err(SynthError::Malformed { clause: 1 })
    );
    let mut db = ClauseDb::new();
    db.push(&[Lit::neg(1)], 0);
    assert_eq!(
        synthesize_levels(&db, 2),
        Err(SynthError::Malformed { clause: 0 })
    );
    let mut db = ClauseDb::new();
    db.push(&[], 0);
    assert_eq!(
        synthesize_levels(&db, 2),
        Err(SynthError::Malformed { clause: 0 })
    );
    let mut db = ClauseDb::new();
    db.push(&[Lit::pos(0), Lit::neg(5)], 0);
    assert_eq!(
        synthesize_levels(&db, 2),
        Err(SynthError::UpdateOutOfRange {
            clause: 0,
            update: 5
        })
    );
    assert_eq!(
        check_sequence(&db, &[0, 1], 2),
        Err(CheckError::UpdateOutOfRange { clause: 0 })
    );
}

#[test]
fn not_a_permutation() {
    let db = ClauseDb::new();
    assert_eq!(check_sequence(&db, &[0, 1, 2], 3), Ok(()));
    for bad in [&[0, 1][..], &[0, 1, 1], &[0, 1, 3], &[0, 1, 2, 3]] {
        assert_eq!(
            check_sequence(&db, bad, 3),
            Err(CheckError::NotAPermutation)
        );
    }
    assert_eq!(check_sequence(&db, &[], 0), Ok(()));
}

#[test]
fn no_clauses_and_no_updates() {
    let db = ClauseDb::new();
    let levels = synthesize_levels(&db, 3).unwrap();
    assert_eq!(levels.level_of, vec![1, 1, 1]);
    assert_eq!(levels.levels, vec![vec![0, 1, 2]]);
    let levels = synthesize_levels(&db, 0).unwrap();
    assert!(levels.levels.is_empty());
    assert!(sequence(&levels).is_empty());
}

#[test]
fn contradictory_clauses_impose_nothing() {
    let mut db = ClauseDb::new();
    db.push(&[Lit::pos(0), Lit::neg(0), Lit::neg(1)], 0);
    let levels = synthesize_levels(&db, 2).unwrap();
    assert_eq!(levels.levels, vec![vec![0, 1]]);
    assert_eq!(check_sequence(&db, &[0, 1], 2), Ok(()));
    assert_eq!(check_sequence(&db, &[1, 0], 2), Ok(()));
}

#[test]
fn chain_levels() {
    // 2 before 1 before 0, and 3 before 0; 4 is in no clause.
    let mut db = ClauseDb::new();
    db.push(&[Lit::neg(1), Lit::pos(0)], 0);
    db.push(&[Lit::neg(2), Lit::pos(1)], 1);
    db.push(&[Lit::neg(3), Lit::pos(0)], 2);
    let levels = synthesize_levels(&db, 5).unwrap();
    assert_eq!(levels.level_of, vec![1, 2, 3, 2, 1]);
    assert_eq!(levels.levels, vec![vec![2], vec![1, 3], vec![0, 4]]);
    assert_eq!(sequence(&levels), vec![2, 1, 3, 0, 4]);
}

#[test]
fn reports_a_concrete_cycle() {
    let mut db = ClauseDb::new();
    db.push(&[Lit::neg(4), Lit::pos(0)], 10); // 4 before 0, unrelated to the cycle
    db.push(&[Lit::neg(3), Lit::pos(1)], 11); // 3 before 1
    db.push(&[Lit::neg(1), Lit::pos(2), Lit::pos(5)], 12); // 1 before 2 and 5
    db.push(&[Lit::neg(2), Lit::neg(0), Lit::pos(3)], 13); // 2 and 0 before 3
    let err = synthesize_levels(&db, 6).unwrap_err();
    assert_eq!(
        err,
        SynthError::Cycle {
            updates: vec![1, 2, 3],
            clauses: vec![2, 3, 1]
        }
    );
    let text = err.to_string();
    assert!(text.contains("1 before 2 (clause 2)"), "{text}");
    assert!(text.contains("3 before 1 (clause 1)"), "{text}");
}

// ---------------------------------------------------------------------------------------------
// Fig. 1 golden (design.md, section 13)

#[test]
fn fig1_golden_clauses() {
    // Update ids as in crates/cursor-model/tests/fixtures/fig1.json.
    const RM_R1_R4: u32 = 0;
    const RM_R2_R3: u32 = 1;
    const RM_R3_R4: u32 = 2;
    const RR_R1_R3: u32 = 3;
    const RR_R2_R4: u32 = 4;
    let (p, n) = (Lit::pos, Lit::neg);
    let mut db = ClauseDb::new();
    // R2 (property instance 1): rm-R2-R3 AND NOT rr-R1-R3.
    db.push(&[p(RM_R2_R3), n(RR_R1_R3)], 1);
    // R4 (property instance 3): the three primes of Table I.
    db.push(&[p(RM_R3_R4), p(RM_R1_R4), n(RR_R2_R4)], 3);
    db.push(&[p(RM_R3_R4), n(RR_R1_R3), n(RR_R2_R4)], 3);
    db.push(&[p(RM_R3_R4), p(RM_R2_R3), n(RR_R1_R3)], 3);
    let stats = db.normalize();
    assert_eq!(stats.subsumed, 1);
    assert_eq!(db.len(), 3);
    assert_eq!(
        contents(&db),
        vec![
            (vec![p(RM_R2_R3), n(RR_R1_R3)], 1),
            (vec![p(RM_R1_R4), p(RM_R3_R4), n(RR_R2_R4)], 3),
            (vec![p(RM_R3_R4), n(RR_R1_R3), n(RR_R2_R4)], 3),
        ]
    );
    let levels = synthesize_levels(&db, 5).unwrap();
    assert_eq!(
        levels.levels,
        vec![vec![RR_R1_R3, RR_R2_R4], vec![RM_R1_R4, RM_R2_R3, RM_R3_R4]]
    );
    let seq = sequence(&levels);
    assert_eq!(check_sequence(&db, &seq, 5), Ok(()));
    // Removing first is unsafe: rm-R2-R3 before rr-R1-R3 makes R2's clause true.
    assert_eq!(
        check_sequence(&db, &[1, 0, 2, 3, 4], 5),
        Err(CheckError::Violated { clause: 0 })
    );
}

#[test]
fn medium_acyclic_instance_from_a_hidden_order() {
    let mut rng = Rng(6);
    let n = 2_000usize;
    let mut perm: Vec<u32> = (0..n as u32).collect();
    for i in (1..n).rev() {
        perm.swap(i, rng.below(i + 1));
    }
    let mut db = ClauseDb::new();
    for i in 0..20_000u32 {
        let len = 2 + rng.below(3);
        let mut idx: Vec<usize> = (0..len).map(|_| rng.below(n)).collect();
        idx.sort();
        idx.dedup();
        if idx.len() < 2 {
            continue;
        }
        let k = 1 + rng.below(idx.len() - 1);
        let c: Vec<Lit> = idx
            .iter()
            .enumerate()
            .map(|(j, &x)| Lit::new(perm[x], j >= k))
            .collect();
        db.push(&c, i);
    }
    db.normalize();
    let levels = synthesize_levels(&db, n).expect("acyclic by construction");
    let seq = sequence(&levels);
    assert_eq!(check_sequence(&db, &seq, n), Ok(()));
    // Reversing the hidden order violates something.
    let mut rev = perm.clone();
    rev.reverse();
    assert!(matches!(
        check_sequence(&db, &rev, n),
        Err(CheckError::Violated { .. })
    ));
}

/// `SubsumptionIndex::subsumes` against the quadratic definition (some clause's literal set is a
/// subset of the cube's), on random databases with repeated, contradictory and empty clauses
/// and random cubes, many of them built as supersets of a clause so that both answers occur.
#[test]
fn subsumption_index_matches_the_definition() {
    let mut rng = Rng(0x5ab5_0001);
    let (mut yes, mut no) = (0usize, 0usize);
    for it in 0..3000 {
        let n = 2 + rng.below(12);
        let m = rng.below(40);
        let mut db = random_db(&mut rng, n, m, it % 2 == 0);
        if it % 97 == 0 {
            db.push(&[], m as u32);
        }
        let idx = SubsumptionIndex::new(&db);
        assert_eq!(idx.len(), db.len());
        assert_eq!(idx.is_empty(), db.is_empty());
        for _ in 0..40 {
            let mut cube: Vec<Lit> = if !db.is_empty() && rng.coin(50) {
                db.clause(rng.below(db.len())).to_vec()
            } else {
                Vec::new()
            };
            for _ in 0..rng.below(6) {
                cube.push(Lit::new(rng.below(n + 2) as u32, rng.coin(50)));
            }
            if rng.coin(30) && !cube.is_empty() {
                // Drop one literal: often no longer a superset.
                cube.swap_remove(rng.below(cube.len()));
            }
            cube.sort_unstable();
            let want = db.iter().any(|(c, _)| c.iter().all(|l| cube.contains(l)));
            assert_eq!(idx.subsumes(&cube), want, "iteration {it}: {cube:?}");
            if want {
                yes += 1;
            } else {
                no += 1;
            }
        }
    }
    assert!(yes > 10_000 && no > 10_000, "{yes} subsumed, {no} not");
}
