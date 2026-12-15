//! The exact fallback on real rule sets.
//!
//! ```text
//! cargo run -p cursor-testkit --release --example ab_fallback -- [--threads N] [--max-nodes M] \
//!     [--max-conflicts C] [--smt2 DIR] <spec.json>...
//! ```
//!
//! For each network spec (as written by `cursor gen`): the analysis of `cursor_core::synthesize`
//! (`analyze_for_synthesis`, the corner check, `normalize`), then `synthesize_levels`. When the
//! stringent rules are cyclic, `synthesize_ab` runs on the same rules and its order is confirmed
//! with `check_sequence`. The options are the defaults of `cursor synth` except for the flags
//! given (`--max-nodes` is its `--max-nodes`). One line per file: updates, rules, literals,
//! outcome, the funnel of the exact search (how many updates and rules reach each step), its
//! counters and its wall time (the fallback alone). When no order exists, the conflicting rules
//! are printed with the property instances they come from.
//!
//! With `--smt2 DIR`, every cyclic rule set is also written to `DIR/<file stem>.smt2` with
//! `write_smt2`, and a conflicting subset to `DIR/<file stem>.core.smt2`, so that an external
//! SMT solver can confirm the outcome.
//!
//! Exit code 0 when every file was handled (whatever the outcome), 1 when an order failed the
//! check or a file could not be read, 2 on a usage error.

use std::process::ExitCode;
use std::time::Instant;

use cursor_core::{analyze_for_synthesis, Options};
use cursor_model::Network;
use cursor_rules::{
    check_sequence, sequence, synthesize_ab, synthesize_levels, write_smt2, AbError, AbOptions,
    AbStats, ClauseDb, SynthError,
};

fn usage() -> ExitCode {
    eprintln!(
        "usage: ab_fallback [--threads N] [--max-nodes M] [--max-conflicts C] [--smt2 DIR] <spec.json>..."
    );
    ExitCode::from(2)
}

/// Writes `db` (or the clauses `subset` of it) as an SMT-LIB script.
fn export(
    net: &Network,
    db: &ClauseDb,
    subset: Option<&[usize]>,
    path: &std::path::Path,
) -> std::io::Result<()> {
    let picked;
    let db = match subset {
        Some(cs) => {
            let mut s = ClauseDb::new();
            for &c in cs {
                s.push(db.clause(c), db.provenance(c));
            }
            picked = s;
            &picked
        }
        None => db,
    };
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    write_smt2(
        db,
        net.num_updates(),
        &|u| net.update_name(u).to_string(),
        &mut f,
    )
}

/// The funnel (what reaches each step) and the solver's counters.
fn stats_line(s: &AbStats) -> String {
    format!(
        "funnel: rule_updates {} rules {} -> components {} ({} updates, {} rules; largest {}/{}) \
         -> greedy valid {} -> solver components {} ({} updates, {} rules, {} rounds) \
         decomposition rounds {} decisions {} propagations {} conflicts {} theory_conflicts {} \
         restarts {} learnt {} deleted {}",
        s.rule_updates,
        s.rules,
        s.components,
        s.component_updates,
        s.component_clauses,
        s.largest_updates,
        s.largest_clauses,
        s.initial_order_valid,
        s.solver_components,
        s.solver_updates,
        s.solver_rules,
        s.solver_rounds,
        s.rounds,
        s.decisions,
        s.propagations,
        s.conflicts,
        s.theory_conflicts,
        s.restarts,
        s.learnt_clauses,
        s.deleted_clauses
    )
}

/// One clause as `!a !b -> c d` with update names.
fn describe_clause(net: &Network, db: &ClauseDb, c: usize) -> String {
    let lits = db.clause(c);
    let side = |neg: bool| {
        lits.iter()
            .filter(|l| l.is_negative() == neg)
            .map(|l| net.update_name(l.update()).to_string())
            .collect::<Vec<_>>()
            .join(" ")
    };
    format!(
        "N = {{{}}} P = {{{}}} (instance {}: {})",
        side(true),
        side(false),
        db.provenance(c),
        net.describe_property(&net.properties[db.provenance(c) as usize])
    )
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut opts = Options::default();
    let mut ab = AbOptions::default();
    let mut smt_dir: Option<std::path::PathBuf> = None;
    while let Some(i) = args.iter().position(|a| a.starts_with("--")) {
        if i + 1 >= args.len() {
            return usage();
        }
        if args[i] == "--smt2" {
            smt_dir = Some(args[i + 1].clone().into());
        } else {
            let Ok(v) = args[i + 1].parse::<u64>() else {
                return usage();
            };
            match args[i].as_str() {
                "--threads" => opts.threads = v as usize,
                "--max-nodes" => opts.max_bdd_nodes = v as usize,
                "--max-conflicts" => ab.max_conflicts = v,
                _ => return usage(),
            }
        }
        args.drain(i..i + 2);
    }
    if args.is_empty() {
        return usage();
    }
    let mut failed = false;
    for path in &args {
        let net = match std::fs::read_to_string(path)
            .map_err(|e| e.to_string())
            .and_then(|t| Network::from_json(&t).map_err(|e| e.to_string()))
        {
            Ok(net) => net,
            Err(e) => {
                eprintln!("{path}: {e}");
                failed = true;
                continue;
            }
        };
        let n = net.num_updates();
        let t = Instant::now();
        let a = match analyze_for_synthesis(&net, &opts) {
            Ok(a) => a,
            Err(e) => {
                println!("{path}: analysis failed: {}", e.describe(&net));
                continue;
            }
        };
        let t_analysis = t.elapsed().as_secs_f64();
        if !a.unsafe_instances.is_empty() {
            println!(
                "{path}: updates {n} unsafe at a corner ({} instances), analysis {t_analysis:.2}s",
                a.unsafe_instances.len()
            );
            continue;
        }
        let mut db = a.clauses;
        db.normalize();
        let head = format!(
            "{path}: updates {n} rules {} literals {}",
            db.len(),
            db.num_lits()
        );
        match synthesize_levels(&db, n) {
            Ok(l) => {
                println!(
                    "{head} stringent: {} levels (no fallback), analysis {t_analysis:.2}s",
                    l.levels.len()
                );
                continue;
            }
            Err(SynthError::Cycle { .. }) => {}
            Err(e) => {
                println!("{head} rejected: {e}");
                failed = true;
                continue;
            }
        }
        let stem = std::path::Path::new(path)
            .file_stem()
            .map_or("rules".into(), |s| s.to_string_lossy().into_owned());
        if let Some(dir) = &smt_dir {
            if let Err(e) = export(&net, &db, None, &dir.join(format!("{stem}.smt2"))) {
                eprintln!("{path}: cannot write the SMT-LIB script: {e}");
                failed = true;
            }
        }
        let t = Instant::now();
        let r = synthesize_ab(&db, n, &ab);
        let secs = t.elapsed().as_secs_f64();
        match r {
            Ok(o) => {
                let ok = check_sequence(&db, &sequence(&o.levels), n).is_ok();
                failed |= !ok;
                println!(
                    "{head} cyclic: ORDER ({} levels, check {}) {} fallback {secs:.3}s analysis {t_analysis:.2}s",
                    o.levels.levels.len(),
                    if ok { "passed" } else { "FAILED" },
                    stats_line(&o.stats)
                );
            }
            Err(AbError::Unsatisfiable {
                clauses,
                minimal,
                stats,
            }) => {
                println!(
                    "{head} cyclic: NO ORDER ({} rules{}) {} fallback {secs:.3}s analysis {t_analysis:.2}s",
                    clauses.len(),
                    if minimal { ", minimal" } else { "" },
                    stats_line(&stats)
                );
                for &c in &clauses {
                    println!("    rule {c}: {}", describe_clause(&net, &db, c));
                }
                if let Some(dir) = &smt_dir {
                    let p = dir.join(format!("{stem}.core.smt2"));
                    if let Err(e) = export(&net, &db, Some(&clauses), &p) {
                        eprintln!("{path}: cannot write the SMT-LIB script: {e}");
                        failed = true;
                    }
                }
            }
            Err(AbError::Budget { stats }) => println!(
                "{head} cyclic: BUDGET {} fallback {secs:.3}s analysis {t_analysis:.2}s",
                stats_line(&stats)
            ),
            Err(e) => {
                println!("{head} rejected: {e}");
                failed = true;
            }
        }
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}
