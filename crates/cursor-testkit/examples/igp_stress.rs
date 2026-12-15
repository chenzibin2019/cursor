//! Stress run of the IGP pipeline on larger networks.
//!
//! ```text
//! cargo run -p cursor-testkit --release --example igp_stress -- <topology> <flows> <seed> [weight_max] [--threads N]
//! ```
//!
//! `topology` is `grid:<w>x<h>` or `sparse:<n>:<extra>` (a random spanning tree on `n` routers
//! plus `extra` random chords). Every link gets a random weight in `1..=weight_max` (default
//! 100) and one update that doubles it. `flows` waypoint properties: a random `(s, d)` and a
//! `via` that lies on every shortest path from `s` to `d` under the initial weights (pairs
//! without one are skipped). Scaling every weight by two keeps every shortest path, so both
//! ends are safe. Prints the outcome of the synthesis and the counters of the symbolic phase.

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap};
use std::process::ExitCode;
use std::time::Instant;

use cursor_core::{analyze, Options};
use cursor_model::spec::{Delta, Dst, LinkSpec, PropertySpec, UpdateSpec};
use cursor_model::{Network, Spec};
use cursor_rules::{check_sequence, sequence, synthesize_levels, SynthError};
use cursor_testkit::Rng;

fn name(i: usize) -> String {
    format!("r{i}")
}

/// Undirected edges `(a, b)` with `a < b`.
fn topology(spec: &str, rng: &mut Rng) -> Result<(usize, Vec<(usize, usize)>), String> {
    if let Some(dims) = spec.strip_prefix("grid:") {
        let (w, h) = dims.split_once('x').ok_or("grid:<w>x<h> expected")?;
        let w: usize = w.parse().map_err(|_| "bad grid width")?;
        let h: usize = h.parse().map_err(|_| "bad grid height")?;
        let mut edges = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                if x + 1 < w {
                    edges.push((i, i + 1));
                }
                if y + 1 < h {
                    edges.push((i, i + w));
                }
            }
        }
        Ok((w * h, edges))
    } else if let Some(rest) = spec.strip_prefix("sparse:") {
        let (n, extra) = rest.split_once(':').ok_or("sparse:<n>:<extra> expected")?;
        let n: usize = n.parse().map_err(|_| "bad router count")?;
        let extra: usize = extra.parse().map_err(|_| "bad chord count")?;
        if n < 2 {
            return Err("need at least two routers".into());
        }
        let mut set = BTreeSet::new();
        for i in 1..n {
            let j = rng.index(i);
            set.insert((j, i));
        }
        let max_edges = n * (n - 1) / 2;
        let mut added = 0;
        while added < extra && set.len() < max_edges {
            let a = rng.index(n);
            let b = rng.index(n);
            if a != b && set.insert((a.min(b), a.max(b))) {
                added += 1;
            }
        }
        Ok((n, set.into_iter().collect()))
    } else {
        Err(format!("unknown topology {spec}"))
    }
}

fn dijkstra(adj: &[Vec<(usize, u64)>], src: usize) -> Vec<u64> {
    let mut dist = vec![u64::MAX; adj.len()];
    let mut heap = BinaryHeap::new();
    dist[src] = 0;
    heap.push(Reverse((0u64, src)));
    while let Some(Reverse((d, x))) = heap.pop() {
        if d > dist[x] {
            continue;
        }
        for &(y, w) in &adj[x] {
            if d + w < dist[y] {
                dist[y] = d + w;
                heap.push(Reverse((d + w, y)));
            }
        }
    }
    dist
}

/// Routers other than `s` and `d` on every shortest path from `s` to `d`.
fn dominators(adj: &[Vec<(usize, u64)>], s: usize, d: usize) -> Vec<usize> {
    let ds = dijkstra(adj, s);
    let dd = dijkstra(adj, d);
    let total = ds[d];
    if total == u64::MAX {
        return Vec::new();
    }
    let on_dag = |x: usize| ds[x] != u64::MAX && dd[x] != u64::MAX && ds[x] + dd[x] == total;
    let candidates: Vec<usize> = (0..adj.len())
        .filter(|&x| x != s && x != d && on_dag(x))
        .collect();
    let mut out = Vec::new();
    let mut seen = vec![false; adj.len()];
    for &skip in &candidates {
        // Can d be reached from s along shortest-path edges without visiting `skip`?
        seen.fill(false);
        seen[s] = true;
        let mut stack = vec![s];
        let mut reached = false;
        while let Some(x) = stack.pop() {
            if x == d {
                reached = true;
                break;
            }
            for &(y, w) in &adj[x] {
                if y != skip && !seen[y] && on_dag(y) && ds[x] + w == ds[y] {
                    seen[y] = true;
                    stack.push(y);
                }
            }
        }
        if !reached {
            out.push(skip);
        }
    }
    out
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // `--threads N` anywhere on the line: worker threads of the pipeline (0, the default, means
    // one per core). Wall times are compared on one thread, since the machine is shared.
    let mut threads = 0usize;
    if let Some(i) = args.iter().position(|a| a == "--threads") {
        if i + 1 >= args.len() {
            eprintln!("--threads needs a value");
            return ExitCode::from(2);
        }
        threads = args[i + 1].parse().expect("threads");
        args.drain(i..i + 2);
    }
    if args.len() < 3 || args.len() > 4 {
        eprintln!(
            "usage: igp_stress <grid:WxH | sparse:N:EXTRA> <flows> <seed> [weight_max] [--threads N]"
        );
        return ExitCode::from(2);
    }
    let flows: usize = args[1].parse().expect("flows");
    let seed: u64 = args[2].parse().expect("seed");
    let wmax: u32 = args.get(3).map_or(100, |w| w.parse().expect("weight_max"));
    let mut rng = Rng::new(seed);
    let (n, edges) = match topology(&args[0], &mut rng) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };

    let t_build = Instant::now();
    let mut spec = Spec::new((0..n).map(name));
    let mut adj = vec![Vec::new(); n];
    for &(a, b) in &edges {
        let w = rng.range(1, u64::from(wmax)) as u32;
        spec.links.push(LinkSpec::new(name(a), name(b), w));
        spec.updates.push(UpdateSpec::new(
            format!("w-{}-{}", name(a), name(b)),
            vec![Delta::set_weight(name(a), name(b), 2 * w)],
        ));
        adj[a].push((b, u64::from(w)));
        adj[b].push((a, u64::from(w)));
    }
    let mut found = 0;
    for _ in 0..100 * flows {
        if found == flows {
            break;
        }
        let s = rng.index(n);
        let d = rng.index(n);
        if s == d {
            continue;
        }
        let doms = dominators(&adj, s, d);
        if doms.is_empty() {
            continue;
        }
        let via = doms[rng.index(doms.len())];
        spec.properties.push(PropertySpec::waypoint(
            name(s),
            Dst::router(name(d)),
            name(via),
        ));
        found += 1;
    }
    let net = match Network::from_spec(&spec) {
        Ok(net) => net,
        Err(e) => {
            eprintln!("invalid instance: {e}");
            return ExitCode::from(1);
        }
    };
    println!(
        "instance: {} seed {seed} weight_max {wmax}: {} routers, {} links, {} updates, {} waypoint properties ({} requested), built in {:.3?}",
        args[0],
        net.num_routers(),
        edges.len(),
        net.num_updates(),
        net.properties.len(),
        flows,
        t_build.elapsed()
    );
    for p in &net.properties {
        println!("  property: {}", net.describe_property(p));
    }

    // `analyze`, then the level-based synthesis steps of `synthesize` on its clauses: the
    // counters of the symbolic phase are then available whatever the outcome, without a second
    // run. The inputs are random, so cyclic stringent rules are reported as such and not handed
    // to the exact search on the A-B rules (which is measured on generated scenarios only).
    let opts = Options {
        threads,
        ..Options::default()
    };
    let t = Instant::now();
    let res = analyze(&net, &opts);
    let t_analyze = t.elapsed();
    let (outcome, code) = match &res {
        Err(e) => (format!("ERROR: {}", e.describe(&net)), ExitCode::from(1)),
        Ok(a) if !a.unsafe_instances.is_empty() => (
            format!("unsafe end configuration ({:?})", a.unsafe_instances),
            ExitCode::from(1),
        ),
        Ok(a) => {
            let mut clauses = a.clauses.clone();
            clauses.normalize();
            match synthesize_levels(&clauses, net.num_updates()) {
                Ok(levels) => {
                    let seq = sequence(&levels);
                    check_sequence(&clauses, &seq, net.num_updates())
                        .expect("the synthesized sequence violates a clause");
                    let sizes: Vec<usize> = levels.levels.iter().map(Vec::len).collect();
                    (
                        format!(
                            "OK, {} levels (sizes {:?}), {} normalized clauses",
                            levels.levels.len(),
                            sizes,
                            clauses.len()
                        ),
                        ExitCode::SUCCESS,
                    )
                }
                Err(SynthError::Cycle { updates, .. }) => (
                    format!(
                        "cyclic stringent rules ({} updates on the cycle), {} normalized clauses",
                        updates.len(),
                        clauses.len()
                    ),
                    ExitCode::from(1),
                ),
                Err(e) => (format!("synthesis error: {e}"), ExitCode::from(1)),
            }
        }
    };
    let wall = t.elapsed();
    println!("outcome: {outcome}");
    println!("time: analyze {t_analyze:.3?} total {wall:.3?}");
    match &res {
        Ok(a) => {
            let s = &a.stats;
            println!(
                "stats: tasks {} threads {} labels {} heap_pushes {} pruned_pushes {} bdd_nodes_created {} peak_nodes {} cache_lookups {} cache_hits {} cubes {} clauses_raw {}",
                s.tasks, s.threads, s.labels, s.heap_pushes, s.pruned_pushes, s.bdd_nodes_created,
                s.peak_nodes, s.cache_lookups, s.cache_hits, s.cubes, s.clauses_raw
            );
            println!(
                "time: slice {:.3?} run {:.3?} merge {:.3?}",
                s.time_slice, s.time_run, s.time_merge
            );
        }
        Err(_) => println!("(no counters: analyze failed)"),
    }
    // Peak resident memory, where the platform reports it (Linux).
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        if let Some(line) = status.lines().find(|l| l.starts_with("VmHWM")) {
            println!("memory: peak resident {}", line["VmHWM:".len()..].trim());
        }
    }
    code
}
