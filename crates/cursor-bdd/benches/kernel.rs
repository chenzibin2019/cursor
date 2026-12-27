//! Workloads W1 to W3 on `cursor-bdd` (docs/design.md, section 3). The same workloads run on
//! OxiDD in `benches/oxidd.rs`.

#[path = "common/mod.rs"]
mod common;

use criterion::{criterion_group, criterion_main, Criterion};

use common::Cursor;

/// W1 tasks per benchmark iteration.
const W1_BATCH: usize = 20;

fn workloads(c: &mut Criterion) {
    let mut e = Cursor::new();
    let mut g = c.benchmark_group("cursor-bdd");
    g.sample_size(20);
    g.bench_function("W1 tiny guards, 20 tasks", |b| {
        let mut seed = 0;
        b.iter(|| {
            seed += 1;
            common::w1(&mut e, seed, W1_BATCH)
        })
    });
    for k in [16, 20, 24] {
        g.bench_function(format!("W2 weight sums k={k}"), |b| {
            b.iter(|| common::w2(&mut e, 7, k..=k))
        });
    }
    g.bench_function("W3a isop W2 guards k=16", |b| {
        b.iter(|| common::w3_sums(&mut e, 7, 16))
    });
    g.bench_function("W3b isop 3-DNF 50..500", |b| {
        b.iter(|| common::w3_dnf(&mut e, 7))
    });
    g.finish();
}

criterion_group!(benches, workloads);
criterion_main!(benches);
