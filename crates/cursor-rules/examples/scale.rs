//! Scale check: 1,000,000 random three-literal clauses over 100,000 updates.
//!
//! The clauses are built from a hidden permutation so that the stringent graph is acyclic: the
//! three updates of a clause are ordered by their position in the permutation, the first one or
//! two become negative literals and the rest positive, so every stringent edge points forward in
//! the permutation.
//!
//! Run with
//! `cargo run -p cursor-rules --release --example scale [clauses] [updates] [seed] [min_len] [max_len]`.
//! Clause lengths are uniform in `min_len..=max_len` (default 3..=3); mixed lengths exercise
//! subsumption.

use std::time::Instant;

use cursor_rules::{check_sequence, sequence, synthesize_levels, ClauseDb, Lit};

/// SplitMix64.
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
}

fn main() {
    let args: Vec<usize> = std::env::args()
        .skip(1)
        .map(|a| a.parse().expect("numeric argument"))
        .collect();
    let clauses = args.first().copied().unwrap_or(1_000_000);
    let updates = args.get(1).copied().unwrap_or(100_000);
    let seed = args.get(2).copied().unwrap_or(1) as u64;
    let min_len = args.get(3).copied().unwrap_or(3);
    let max_len = args.get(4).copied().unwrap_or(min_len.max(3));
    assert!(2 <= min_len && min_len <= max_len && max_len <= 8 && updates >= max_len);
    let mut rng = Rng(seed);

    // Hidden permutation: rank[u] is u's position.
    let mut perm: Vec<u32> = (0..updates as u32).collect();
    for i in (1..updates).rev() {
        perm.swap(i, rng.below(i + 1));
    }
    let mut rank = vec![0u32; updates];
    for (i, &u) in perm.iter().enumerate() {
        rank[u as usize] = i as u32;
    }

    let t = Instant::now();
    let mut db = ClauseDb::with_capacity(clauses, 3 * clauses);
    for i in 0..clauses {
        let len = min_len + rng.below(max_len - min_len + 1);
        let mut us = [0u32; 8];
        let us = &mut us[..len];
        'draw: loop {
            for j in 0..len {
                us[j] = rng.below(updates) as u32;
                if us[..j].contains(&us[j]) {
                    continue 'draw;
                }
            }
            break;
        }
        us.sort_by_key(|&u| rank[u as usize]);
        let negatives = 1 + rng.below(len - 1);
        let mut lits = [Lit::pos(0); 8];
        let lits = &mut lits[..len];
        for (j, &u) in us.iter().enumerate() {
            lits[j] = Lit::new(u, j >= negatives);
        }
        // Scramble literal order so normalize has work to do.
        lits.swap(0, rng.below(len));
        db.push(lits, i as u32);
    }
    let gen = t.elapsed();

    let t = Instant::now();
    let stats = db.normalize();
    let normalize = t.elapsed();

    let t = Instant::now();
    let levels = synthesize_levels(&db, updates).expect("acyclic by construction");
    let synth = t.elapsed();

    let t = Instant::now();
    let seq = sequence(&levels);
    check_sequence(&db, &seq, updates).expect("the produced sequence satisfies every clause");
    let check = t.elapsed();

    println!("clauses {clauses}, updates {updates}, seed {seed}, lengths {min_len}..={max_len}");
    println!("generate           {:>9.1} ms", gen.as_secs_f64() * 1e3);
    println!(
        "normalize          {:>9.1} ms  ({} in, {} contradictory, {} duplicates, {} subsumed, {} out)",
        normalize.as_secs_f64() * 1e3,
        stats.input,
        stats.contradictory,
        stats.duplicates,
        stats.subsumed,
        stats.output
    );
    println!(
        "synthesize_levels  {:>9.1} ms  ({} levels)",
        synth.as_secs_f64() * 1e3,
        levels.levels.len()
    );
    println!("sequence + check   {:>9.1} ms", check.as_secs_f64() * 1e3);
    println!(
        "total (3 phases)   {:>9.1} ms",
        (normalize + synth + check).as_secs_f64() * 1e3
    );
}
