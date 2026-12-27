//! Stress run of the BGP pipeline on generated scenario instances.
//!
//! ```text
//! cargo run -p cursor-testkit --release --example bgp_stress -- <scenario> <topology> \
//!     [--shared-prefix] [--primary-prefix] [--threads N] [--seed S] [--max-nodes N] \
//!     [--max-cubes N]
//! ```
//!
//! Generates the instance with `cursor-scenarios` (default parameters apart from the flags),
//! lowers it, runs `synthesize` (default options apart from the threads and the two budgets,
//! `Options::max_bdd_nodes` and `Options::max_cubes_per_property`), and prints the outcome,
//! every counter and the wall time of every phase: generate, lower, analyze (slice with the
//! RMG, run, merge), normalize, levels, check. When `synthesize` fails after the symbolic
//! phase, the counters come from a separate `analyze` run.

use std::process::ExitCode;
use std::time::Instant;

use cursor_core::{analyze, synthesize, Error, Options, Stats};
use cursor_model::Network;
use cursor_scenarios::{generate, topology, Params, Scenario};

fn usage() -> ExitCode {
    eprintln!(
        "usage: bgp_stress <scenario> <topology> [--shared-prefix] [--primary-prefix] [--threads N] [--seed S] [--max-nodes N] [--max-cubes N]"
    );
    ExitCode::from(2)
}

fn print_stats(s: &Stats) {
    println!(
        "stats: tasks {} threads {} labels {} heap_pushes {} pruned_pushes {} bdd_nodes_created {} peak_nodes {} cache_lookups {} cache_hits {} cubes {} clauses_raw {} clauses {} levels {}",
        s.tasks, s.threads, s.labels, s.heap_pushes, s.pruned_pushes, s.bdd_nodes_created,
        s.peak_nodes, s.cache_lookups, s.cache_hits, s.cubes, s.clauses_raw, s.clauses, s.levels
    );
    println!(
        "bgp: classes {} collapsed {} rmg_nodes {} rmg_edges {} rmg_nodes_visited {} pushes {} candidates {} sweeps {} cost_tiers {} igp_runs {}",
        s.bgp_classes, s.bgp_collapsed_classes, s.rmg_nodes, s.rmg_edges, s.rmg_nodes_visited,
        s.bgp_pushes, s.bgp_candidates, s.bgp_sweeps, s.bgp_cost_tiers, s.bgp_igp_runs
    );
    println!(
        "time: analyze: slice {:.3?} (rmg {:.3?}) run {:.3?} merge {:.3?}; normalize {:.3?} levels {:.3?} check {:.3?}",
        s.time_slice, s.time_rmg, s.time_run, s.time_merge, s.time_normalize, s.time_levels,
        s.time_check
    );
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
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--shared-prefix" => params.shared_prefix = true,
            "--primary-prefix" => params.primary_prefix = true,
            "--threads" | "--seed" | "--max-nodes" | "--max-cubes" if i + 1 < args.len() => {
                let Ok(v) = args[i + 1].parse::<u64>() else {
                    return usage();
                };
                match args[i].as_str() {
                    "--threads" => opts.threads = v as usize,
                    "--seed" => params.seed = v,
                    "--max-nodes" => opts.max_bdd_nodes = v as usize,
                    _ => opts.max_cubes_per_property = v as usize,
                }
                i += 1;
            }
            _ => return usage(),
        }
        i += 1;
    }

    let t = Instant::now();
    let topo = match topology(topo_spec, params.seed) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let spec = match generate(scenario, &topo, &params) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let t_gen = t.elapsed();
    let t = Instant::now();
    let net = match Network::from_spec(&spec) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("invalid instance: {e}");
            return ExitCode::from(1);
        }
    };
    let t_lower = t.elapsed();
    println!(
        "instance: {scenario} {topo_spec}{}{} seed {}: {} routers, {} links, {} sessions, {} external routes, {} prefixes, {} updates, {} property instances",
        if params.shared_prefix { " --shared-prefix" } else { "" },
        if params.primary_prefix { " --primary-prefix" } else { "" },
        params.seed,
        net.num_routers(),
        spec.links.len(),
        spec.ibgp.len(),
        spec.external.len(),
        net.num_prefixes(),
        net.num_updates(),
        net.properties.len()
    );
    println!(
        "options: max_bdd_nodes {} max_cubes_per_property {}",
        opts.max_bdd_nodes, opts.max_cubes_per_property
    );
    println!("time: generate {t_gen:.3?} lower {t_lower:.3?}");

    let t = Instant::now();
    let res = synthesize(&net, &opts);
    let wall = t.elapsed();
    let code = match &res {
        Ok(out) => {
            let sizes: Vec<usize> = out.levels.iter().map(Vec::len).collect();
            println!(
                "outcome: OK, {} levels (sizes {:?}), {} normalized clauses",
                out.levels.len(),
                sizes,
                out.clauses.len()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            let text = e.describe(&net).to_string();
            let short: String = text.chars().take(600).collect();
            println!(
                "outcome: ERROR: {short}{}",
                if text.len() > short.len() { " ..." } else { "" }
            );
            ExitCode::from(1)
        }
    };
    println!("time: synthesize total {wall:.3?}");
    match &res {
        Ok(out) => print_stats(&out.stats),
        Err(Error::TaskTooLarge { .. }) => println!("(no counters: a task exceeded its budget)"),
        Err(_) => match analyze(&net, &opts) {
            Ok(a) => {
                println!("(counters of a separate analyze run)");
                print_stats(&a.stats)
            }
            Err(_) => println!("(analyze fails too: no counters)"),
        },
    }
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        if let Some(line) = status.lines().find(|l| l.starts_with("VmHWM")) {
            println!("memory: peak resident {}", line["VmHWM:".len()..].trim());
        }
    }
    code
}
