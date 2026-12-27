//! Concrete walk along a synthesized order: an end-to-end check of an instance that is too
//! large for the exhaustive tests.
//!
//! ```text
//! cargo run -p cursor-testkit --release --example walk -- <scenario> <topology> \
//!     [--shared-prefix] [--primary-prefix] [--waypoints-only] [--egress-waypoints] \
//!     [--egresses K] [--flows F] [--seed S] [--threads N] [--fallback-search S] [--reversed] \
//!     [--order FILE]
//! cargo run -p cursor-testkit --release --example walk -- clos-refresh clos:<pods>[:...] \
//!     [--spine-planes K] [--spine-swaps R] [--fabric-every M] [--min-paths K] [--threads N] \
//!     [--fallback-search S] [--reversed] [--order FILE]
//! ```
//!
//! Generates the instance with `cursor-scenarios`, runs `synthesize` (with the exact search on
//! the A-B rules when the stringent rules are cyclic, by default the learn search, `solver` or
//! `learn` with `--fallback-search` as in `cursor synth`; the output says when it found the
//! order), and then builds each of
//! the `n + 1` configurations along the returned sequence concretely (plain Dijkstra and plain
//! BiNode, `cursor_testkit::brute`; for `clos-refresh` plain eBGP, `cursor_testkit::path_vector`)
//! and checks every property instance in it. With
//! `--egress-waypoints` the instances read by egress are also checked under that reading.
//! `--reversed` walks the sequence backwards instead: a control that shows the check finding
//! violations, since that order breaks the rules of every paper scenario that has any. Not for
//! `clos-refresh`: undoing every cable move gives the same path counts (a pod ahead becomes a pod
//! behind, `m` moved cables become `m` unmoved ones), so a safe order reversed is safe too; use
//! `--order` with a hand-written order instead.
//! `--order FILE` walks the update order in FILE instead of synthesizing one: the JSON output of
//! `cursor synth` (its `sequence`), update names separated by white space, or update indices of
//! the instance separated by white space (a file of numbers only). It checks orders found outside
//! the tool: a hand-written one, such as an operator's pod-by-pod plan, or one read from an SMT
//! solver's model of the paper's formula (`--smt2`, `eval/eval.py`). The first violation is
//! reported with the number of paths a multi-path instance had there.
//!
//! This is test code (design.md, ground rule 1): it walks one sequence, it does not search, and
//! the tool does not link it. Every configuration is evaluated from scratch, so the cost is
//! `n + 1` times the size of the network: a few tens of thousands of updates are practical.
//!
//! Exit code 0 when no instance is violated anywhere, 1 when one is or when `synthesize` finds
//! no order (also when no safe order exists or the conflict budget of the exact search runs
//! out), 2 on a usage error.

use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use cursor_core::igp::Graph;
use cursor_core::{synthesize, Error, Options};
use cursor_model::{Network, Property, PropertyKind, Target};
use cursor_rules::AbSearch;
use cursor_scenarios::{
    generate, generate_clos, topology, ClosParams, ClosShape, Params, Scenario, CLOS_REFRESH,
};
use cursor_testkit::brute::{prefix_assignment, State};

fn usage() -> ExitCode {
    eprintln!(
        "usage: walk <scenario> <topology> [--shared-prefix] [--primary-prefix] [--waypoints-only] [--egress-waypoints] [--egresses K] [--flows F] [--seed S] [--threads N] [--fallback-search solver|learn] [--reversed] [--order FILE]\n       walk clos-refresh clos:<pods>[:<planes>:<spines>:<tors>] [--spine-planes K] [--spine-swaps R] [--fabric-every M] [--min-paths K] [--threads N] [--fallback-search solver|learn] [--reversed] [--order FILE]"
    );
    ExitCode::from(2)
}

/// The update order in `path`: the `sequence` of a `cursor synth` output, update names separated
/// by white space, or update indices separated by white space; as update ids of `net`, which must
/// be a permutation.
fn read_order(net: &Network, path: &str) -> Result<Vec<u32>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let names: Vec<String> = if text.trim_start().starts_with('{') {
        let v: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))?;
        v["sequence"]
            .as_array()
            .ok_or_else(|| format!("{path}: no `sequence` array"))?
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::to_string)
                    .ok_or("non-string update name")
            })
            .collect::<Result<_, _>>()?
    } else {
        text.split_whitespace().map(str::to_string).collect()
    };
    let id: std::collections::HashMap<&str, u32> = net
        .updates
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i as u32))
        .collect();
    // A file of numbers only holds update indices (no generated update name is a number).
    let indices: Option<Vec<u32>> = names.iter().map(|n| n.parse::<u32>().ok()).collect();
    let seq: Vec<u32> = match indices {
        Some(seq) if !seq.is_empty() => seq,
        _ => names
            .iter()
            .map(|n| {
                id.get(n.as_str())
                    .copied()
                    .ok_or(format!("unknown update {n}"))
            })
            .collect::<Result<_, _>>()?,
    };
    let mut sorted = seq.clone();
    sorted.sort_unstable();
    if sorted != (0..net.num_updates() as u32).collect::<Vec<_>>() {
        return Err(format!(
            "{path}: not a permutation of the {} updates",
            net.num_updates()
        ));
    }
    Ok(seq)
}

/// The egress reading of design.md, section 9, in one configuration: a waypoint instance
/// towards a prefix that the waypoint announces (whatever the presence of that route) is
/// violated iff the source is not the waypoint and selects a route announced elsewhere.
/// FALSE for every other instance.
fn egress_violated(net: &Network, st: &mut State<'_>, p: &Property) -> bool {
    let (PropertyKind::Waypoint { via }, Target::Prefix(x)) = (p.kind, p.dst) else {
        return false;
    };
    if p.src == via
        || !net
            .externals
            .iter()
            .any(|e| e.prefix == x && e.router == via)
    {
        return false;
    }
    match st.selection(x)[2 * p.src as usize + 1] {
        Some(f) => net.externals[f as usize].router != via,
        None => false,
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        return usage();
    }
    let clos = args[0] == CLOS_REFRESH;
    let scenario = if clos {
        None
    } else {
        let Ok(scenario) = args[0].parse::<Scenario>() else {
            eprintln!("unknown scenario {}", args[0]);
            return usage();
        };
        Some(scenario)
    };
    let topo_spec = &args[1];
    let mut params = Params::default();
    let mut opts = Options::default();
    let mut threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut reversed = false;
    let mut order_file: Option<String> = None;
    let mut clos_params = if clos {
        match ClosShape::parse(topo_spec) {
            Ok(shape) => Some(ClosParams::new(shape)),
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(2);
            }
        }
    } else {
        None
    };
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--shared-prefix" => params.shared_prefix = true,
            "--primary-prefix" => params.primary_prefix = true,
            "--waypoints-only" => params.waypoints_only = true,
            "--egress-waypoints" => opts.egress_waypoints = true,
            "--reversed" => reversed = true,
            "--order" if i + 1 < args.len() => {
                order_file = Some(args[i + 1].clone());
                i += 1;
            }
            "--fallback-search" if i + 1 < args.len() => {
                opts.fallback_search = match args[i + 1].as_str() {
                    "solver" => AbSearch::Solver,
                    "learn" => AbSearch::Learn,
                    _ => return usage(),
                };
                i += 1;
            }
            "--spine-planes" | "--spine-swaps" | "--fabric-every" | "--min-paths"
                if i + 1 < args.len() && clos_params.is_some() =>
            {
                let (Ok(v), Some(cp)) = (args[i + 1].parse::<usize>(), clos_params.as_mut()) else {
                    return usage();
                };
                match args[i].as_str() {
                    "--spine-planes" => cp.spine_planes = v,
                    "--spine-swaps" => cp.spine_swaps = v,
                    "--fabric-every" => cp.fabric_every = v,
                    _ => cp.min_paths = v,
                }
                i += 1;
            }
            "--egresses" | "--flows" | "--seed" | "--threads" if i + 1 < args.len() => {
                let Ok(v) = args[i + 1].parse::<u64>() else {
                    return usage();
                };
                match args[i].as_str() {
                    "--egresses" => params.egresses = Some(v as usize),
                    "--flows" => params.flows = v as usize,
                    "--seed" => params.seed = v,
                    _ => threads = (v as usize).max(1),
                }
                i += 1;
            }
            _ => return usage(),
        }
        i += 1;
    }
    opts.threads = threads;

    let generated = match (scenario, &clos_params) {
        (Some(sc), _) => topology(topo_spec, params.seed).and_then(|t| generate(sc, &t, &params)),
        (None, Some(cp)) => generate_clos(cp),
        (None, None) => unreachable!("clos_params is set for clos-refresh"),
    };
    let spec = match generated {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let net = match Network::from_spec(&spec) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("invalid instance: {e}");
            return ExitCode::from(1);
        }
    };
    let nu = net.num_updates();
    println!(
        "instance: {} {topo_spec} seed {}: {} routers, {} updates, {} property instances",
        args[0],
        params.seed,
        net.num_routers(),
        nu,
        net.properties.len()
    );

    let given = match order_file.as_deref().map(|f| read_order(&net, f)) {
        Some(Ok(seq)) => Some(seq),
        Some(Err(e)) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
        None => None,
    };
    let sequence = match given {
        Some(seq) => {
            println!(
                "order: {} updates from {}",
                seq.len(),
                order_file.unwrap_or_default()
            );
            seq
        }
        None => match synthesized(&net, &opts) {
            Some(seq) => seq,
            None => return ExitCode::from(1),
        },
    };
    let mut walked = sequence;
    if reversed {
        walked.reverse();
        println!("control: walking the sequence backwards");
    }
    walk(&net, &opts, &walked, threads)
}

/// The order `synthesize` returns, after printing what it did; `None` when it found none.
fn synthesized(net: &Network, opts: &Options) -> Option<Vec<u32>> {
    let nu = net.num_updates();
    let t = Instant::now();
    let out = match synthesize(net, opts) {
        Ok(out) => out,
        Err(e) => {
            let text = e.describe(net).to_string();
            let short: String = text.chars().take(600).collect();
            let what = match &e {
                Error::NoSafeOrder { clauses, .. } => {
                    format!("no safe order exists ({} conflicting rules)", clauses.len())
                }
                Error::SearchBudget { limit, .. } => {
                    format!("the exact search reached its budget of {limit} conflicts")
                }
                _ => "no order".to_string(),
            };
            println!("synthesize: {what}: {short}");
            return None;
        }
    };
    println!(
        "synthesize: {} rules, {} levels, {:.3?}",
        out.clauses.len(),
        out.levels.len(),
        t.elapsed()
    );
    if let Some(f) = &out.stats.fallback {
        // Under the learn search: the components it settled, its dead ends and hand-overs.
        let learn = f.learn.map_or_else(String::new, |l| {
            format!(
                "learn search on {} with {} dead ends and {} hand-overs, ",
                l.learn_components, l.dead_ends, l.handoffs
            )
        });
        println!(
            "synthesize: cyclic stringent rules; the exact search found the order \
             ({} components left by the decomposition, {} settled by the greedy order, \
             {learn}solver on {} with {} rules, {} conflicts, {:.3?})",
            f.components,
            f.greedy_components,
            f.solver_components,
            f.solver_rules,
            f.conflicts,
            f.time
        );
    }
    let mut sorted = out.sequence.clone();
    sorted.sort_unstable();
    assert_eq!(
        sorted,
        (0..nu as u32).collect::<Vec<_>>(),
        "the sequence is not a permutation of the updates"
    );

    Some(out.sequence)
}

/// Checks every property instance in each of the configurations along `walked`.
fn walk(net: &Network, opts: &Options, walked: &[u32], threads: usize) -> ExitCode {
    let nu = net.num_updates();
    // Configuration k is the one after the first k updates of the walked sequence; thread t
    // takes k = t, t + threads, ...
    let g = Graph::from_network(net);
    let checks = AtomicU64::new(0);
    let violated = AtomicU64::new(0);
    let first: Mutex<Option<(usize, usize, bool)>> = Mutex::new(None);
    let t = Instant::now();
    std::thread::scope(|scope| {
        for start in 0..threads {
            let g = &g;
            let (checks, violated, first) = (&checks, &violated, &first);
            scope.spawn(move || {
                for k in (start..=nu).step_by(threads) {
                    let a = prefix_assignment(nu, walked, k);
                    let mut st = State::new(net, g, &a, opts.ecmp);
                    for (idx, p) in net.properties.iter().enumerate() {
                        let default = st.violated(p);
                        let egress = opts.egress_waypoints && egress_violated(net, &mut st, p);
                        if default || egress {
                            violated.fetch_add(1, Ordering::Relaxed);
                            let mut f = first.lock().unwrap();
                            if f.is_none_or(|(k0, i0, _)| (k, idx) < (k0, i0)) {
                                *f = Some((k, idx, default));
                            }
                        }
                    }
                    checks.fetch_add(net.properties.len() as u64, Ordering::Relaxed);
                }
            });
        }
    });
    let bad = violated.load(Ordering::Relaxed);
    println!(
        "walk: {} configurations, {} property checks, {} violated, {:.3?}",
        nu + 1,
        checks.load(Ordering::Relaxed),
        bad,
        t.elapsed()
    );
    if let Some((k, idx, default)) = *first.lock().unwrap() {
        let p = &net.properties[idx];
        let mut paths = String::new();
        if let PropertyKind::MultiPath { min_paths } = p.kind {
            let a = prefix_assignment(nu, walked, k);
            let mut st = State::new(net, &g, &a, opts.ecmp);
            let cap = u64::from(min_paths);
            let n = match p.dst {
                Target::Router(d) => Some(st.forwarding(d).paths(&g, p.src, cap)),
                Target::Prefix(x) if !net.ebgp.is_empty() => {
                    Some(st.path_vector(x).paths(p.src, cap))
                }
                Target::Prefix(_) => None,
            };
            if let Some(n) = n {
                paths = format!(", {n} paths there");
            }
        }
        let last = if k > 0 {
            format!(" (the last one {})", net.updates[walked[k - 1] as usize])
        } else {
            String::new()
        };
        println!(
            "first violation: after {k} updates{last}, {} ({} reading{paths})",
            net.describe_property(p),
            if default { "default" } else { "egress" }
        );
    }
    if bad == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
