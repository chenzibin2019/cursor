//! The M1 gate: workloads W1 to W3 on `cursor-bdd` and on OxiDD, timed with `Instant`.
//!
//! Run with `cargo run -p cursor-bdd --release --example gate`. Every workload runs once per
//! engine as a warm-up and then `REPEAT` times, each run with a different seed; the table
//! reports the sum of the timed runs. Distinct seeds matter: OxiDD keeps nodes and cache entries
//! across tasks until it collects garbage, so rerunning identical inputs would measure its
//! cache, not its apply. Both engines see identical inputs, and the checksums (which depend only
//! on the functions computed) must agree.

#[path = "../benches/common/mod.rs"]
mod common;

use std::time::Duration;

use common::{Cursor, Engine, Oxidd, Run};

const REPEAT: usize = 3;
const SEED: u64 = 2024;
const W1_TASKS: usize = 2_000;
const W2_KS: std::ops::RangeInclusive<usize> = 16..=24;
const W3_K: usize = 16;

/// One warm-up run, then the sum of `REPEAT` runs, each with its own seed.
fn measure<E: Engine>(e: &mut E, f: impl Fn(&mut E, u64) -> Run) -> Run {
    let _ = f(e, SEED);
    let mut total = Run::default();
    for i in 1..=REPEAT as u64 {
        total.add(f(e, SEED + 1000 * i));
    }
    total
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1e3)
}

fn ns_per_op(r: &Run) -> f64 {
    r.time.as_secs_f64() * 1e9 / r.ops.max(1) as f64
}

fn row(name: &str, unit: &str, c: &Run, o: &Run) {
    let ratio = o.time.as_secs_f64() / c.time.as_secs_f64();
    let check = if c.checksum == o.checksum && c.ops == o.ops {
        ""
    } else {
        "  CHECKSUM MISMATCH"
    };
    println!(
        "{name:<28} {:>10} {unit:<5} {:>11} {:>9.1} {:>11} {:>9.1} {:>8.2}x{check}",
        c.ops,
        ms(c.time),
        ns_per_op(c),
        ms(o.time),
        ns_per_op(o),
        ratio
    );
}

/// Time of `n` conjunctions that end in a terminal case (`x AND TRUE`): the fixed cost of one
/// call through the engine's API, with no node access.
fn call_overhead<E: Engine>(e: &mut E, n: u32) -> f64 {
    e.begin_task();
    let v = e.new_var();
    let x = e.lit(v, true);
    let t = e.tt();
    let start = std::time::Instant::now();
    for _ in 0..n {
        std::hint::black_box(e.and(std::hint::black_box(&x), &t));
    }
    start.elapsed().as_secs_f64() * 1e9 / f64::from(n)
}

fn main() {
    let mut cursor = Cursor::new();
    // W1 on OxiDD in two reset mappings: collect garbage after every task with a small apply
    // cache (every collection clears the whole cache), or every 16 tasks with a larger one.
    // These were the best settings of a sweep over cache sizes 2^10..2^16 and collection
    // intervals 1..256.
    let mut ox_w1_each = Oxidd::new(1 << 22, 1 << 10, 64, 1);
    let mut ox_w1_lazy = Oxidd::new(1 << 22, 1 << 14, 64, 16);
    // W2 and W3: apply cache 2^18 (best of 2^14..2^22), garbage collected every 64 tasks.
    let mut ox_big = Oxidd::new(1 << 23, 1 << 18, 64, 64);

    println!(
        "{:<28} {:>10} {:<5} {:>11} {:>9} {:>11} {:>9} {:>9}",
        "workload", "ops", "", "cursor", "ns/op", "oxidd", "ns/op", "ox/cur"
    );

    let c = measure(&mut cursor, |e, s| common::w1(e, s, W1_TASKS));
    let o_each = measure(&mut ox_w1_each, |e, s| common::w1(e, s, W1_TASKS));
    let o_lazy = measure(&mut ox_w1_lazy, |e, s| common::w1(e, s, W1_TASKS));
    row("W1 tiny guards (ox gc/task)", "ops", &c, &o_each);
    row("W1 tiny guards (ox gc/16)", "ops", &c, &o_lazy);

    let c = measure(&mut cursor, |e, s| common::w2(e, s, W2_KS));
    let o = measure(&mut ox_big, |e, s| common::w2(e, s, W2_KS));
    row("W2 weight sums k=16..24", "ops", &c, &o);

    let c = measure(&mut cursor, |e, s| common::w3_sums(e, s, W3_K));
    let o = measure(&mut ox_big, |e, s| common::w3_sums(e, s, W3_K));
    row("W3a isop W2 guards k=16", "cubes", &c, &o);

    let c = measure(&mut cursor, common::w3_dnf);
    let o = measure(&mut ox_big, common::w3_dnf);
    row("W3b isop 3-DNF 50..500", "cubes", &c, &o);

    println!(
        "fixed cost of one terminal-case `and` call: cursor {:.1} ns, oxidd {:.1} ns",
        call_overhead(&mut cursor, 10_000_000),
        call_overhead(&mut ox_w1_each, 10_000_000)
    );

    let s = cursor.m.stats();
    println!(
        "cursor-bdd: nodes created {}, peak nodes {}, cache lookups {}, hits {} ({:.1}%)",
        s.nodes_created,
        s.peak_nodes,
        s.cache_lookups,
        s.cache_hits,
        100.0 * s.cache_hits as f64 / s.cache_lookups.max(1) as f64
    );
}
