//! Concrete walk along a synthesized order: an end-to-end check of an instance that is too
//! large for the exhaustive tests.
//!
//! ```text
//! cargo run -p cursor-testkit --release --example walk -- <scenario> <topology> \
//!     [--shared-prefix] [--primary-prefix] [--waypoints-only] [--egress-waypoints] \
//!     [--egresses K] [--flows F] [--seed S] [--threads N] [--reversed] [--order FILE]
//! ```
//!
//! Generates the instance with `cursor-scenarios`, runs `synthesize` (with the exact search on
//! the A-B rules when the stringent rules are cyclic; the output says when it found the
//! order), and then builds each of
//! the `n + 1` configurations along the returned sequence concretely (plain Dijkstra and plain
//! BiNode, `cursor_testkit::brute`) and checks every property instance in it. With
//! `--egress-waypoints` the instances read by egress are also checked under that reading.
//! `--reversed` walks the sequence backwards instead: a control that shows the check finding
//! violations, since that order breaks the rules of every scenario that has any.
//! `--order FILE` walks the order in `FILE` instead of synthesizing one: the update indices of
//! the instance, separated by white space, every index once. It checks orders found outside the
//! tool, such as one read from an SMT solver's model of the paper's formula (`--smt2`).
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
use cursor_scenarios::{generate, topology, Params, Scenario};
use cursor_testkit::brute::{prefix_assignment, State};

fn usage() -> ExitCode {
    eprintln!(
        "usage: walk <scenario> <topology> [--shared-prefix] [--primary-prefix] [--waypoints-only] [--egress-waypoints] [--egresses K] [--flows F] [--seed S] [--threads N] [--reversed] [--order FILE]"
    );
    ExitCode::from(2)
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
    let Ok(scenario) = args[0].parse::<Scenario>() else {
        eprintln!("unknown scenario {}", args[0]);
        return usage();
    };
    let topo_spec = &args[1];
    let mut params = Params::default();
    let mut opts = Options::default();
    let mut threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut reversed = false;
    let mut order_file: Option<String> = None;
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

    let spec = match topology(topo_spec, params.seed).and_then(|t| generate(scenario, &t, &params))
    {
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
        "instance: {scenario} {topo_spec} seed {}: {} routers, {} updates, {} property instances",
        params.seed,
        net.num_routers(),
        nu,
        net.properties.len()
    );

    let sequence: Vec<u32> = if let Some(path) = &order_file {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("{path}: {e}");
                return ExitCode::from(2);
            }
        };
        let mut seq = Vec::with_capacity(nu);
        for tok in text.split_whitespace() {
            match tok.parse::<u32>() {
                Ok(v) => seq.push(v),
                Err(_) => {
                    eprintln!("{path}: {tok} is not an update index");
                    return ExitCode::from(2);
                }
            }
        }
        let mut sorted = seq.clone();
        sorted.sort_unstable();
        if sorted != (0..nu as u32).collect::<Vec<_>>() {
            eprintln!("{path}: not every update index 0..{nu} exactly once");
            return ExitCode::from(2);
        }
        println!("order: {nu} updates read from {path}");
        seq
    } else {
        let t = Instant::now();
        let out = match synthesize(&net, &opts) {
            Ok(out) => out,
            Err(e) => {
                let text = e.describe(&net).to_string();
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
                return ExitCode::from(1);
            }
        };
        println!(
            "synthesize: {} rules, {} levels, {:.3?}",
            out.clauses.len(),
            out.levels.len(),
            t.elapsed()
        );
        if let Some(f) = &out.stats.fallback {
            println!(
                "synthesize: cyclic stringent rules; the exact search found the order \
                 ({} components left by the decomposition, {} settled by the greedy order, \
                 solver on {} with {} rules, {} conflicts, {:.3?})",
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
        out.sequence
    };

    let mut walked = sequence;
    if reversed {
        walked.reverse();
        println!("control: walking the sequence backwards");
    }

    // Configuration k is the one after the first k updates of the walked sequence; thread t
    // takes k = t, t + threads, ...
    let g = Graph::from_network(&net);
    let checks = AtomicU64::new(0);
    let violated = AtomicU64::new(0);
    let first: Mutex<Option<(usize, usize, bool)>> = Mutex::new(None);
    let t = Instant::now();
    std::thread::scope(|scope| {
        for start in 0..threads {
            let (net, g, walked, opts) = (&net, &g, &walked, &opts);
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
        println!(
            "first violation: after {k} updates, {} ({} reading)",
            net.describe_property(&net.properties[idx]),
            if default { "default" } else { "egress" }
        );
    }
    if bad == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
