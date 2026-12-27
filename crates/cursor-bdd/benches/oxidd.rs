//! Workloads W1 to W3 on OxiDD's complement-edge BDD, single-threaded, for comparison with
//! `benches/kernel.rs`. See `common::Oxidd` for how "reset per task" is mapped.

#[path = "common/mod.rs"]
mod common;

use criterion::{criterion_group, criterion_main, Criterion};

use common::Oxidd;

/// W1 tasks per benchmark iteration.
const W1_BATCH: usize = 20;

fn workloads(c: &mut Criterion) {
    let mut g = c.benchmark_group("oxidd");
    g.sample_size(20);
    let mut small = Oxidd::new(1 << 22, 1 << 14, 64, 16);
    g.bench_function("W1 tiny guards, 20 tasks", |b| {
        let mut seed = 0;
        b.iter(|| {
            seed += 1;
            common::w1(&mut small, seed, W1_BATCH)
        })
    });
    drop(small);
    let mut big = Oxidd::new(1 << 23, 1 << 18, 64, 64);
    for k in [16, 20, 24] {
        g.bench_function(format!("W2 weight sums k={k}"), |b| {
            b.iter(|| common::w2(&mut big, 7, k..=k))
        });
    }
    g.bench_function("W3a isop W2 guards k=16", |b| {
        b.iter(|| common::w3_sums(&mut big, 7, 16))
    });
    g.bench_function("W3b isop 3-DNF 50..500", |b| {
        b.iter(|| common::w3_dnf(&mut big, 7))
    });
    g.finish();
}

criterion_group!(benches, workloads);
criterion_main!(benches);
