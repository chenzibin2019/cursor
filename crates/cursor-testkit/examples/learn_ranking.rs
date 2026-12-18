//! The learn search of the fallback with and without its learnt-first ranking, on the same inputs.
//!
//! ```text
//! cargo run -p cursor-testkit --release --example learn_ranking -- [--max-dead-ends N] [FILE]
//! ```
//!
//! Reads IGP inputs, one per line as `<scenario> <topology> <flows> <seed>` (the parameters of
//! `cursor gen <scenario> --topology <topology> --flows <flows> --seed <seed>`), from FILE or
//! standard input. Each input is generated and analysed as `cursor synth` does, and its rules are
//! searched by `synthesize_ab` with `AbSearch::Learn` twice: with `AbTuning::learnt_first` off
//! (the next update is the first available one in the reference order, and a learnt rule only
//! blocks, like any other rule) and on (the default: the updates that satisfy the most
//! unsatisfied learnt rules go first). The two differ only after a first dead end, so the inputs
//! worth running are those on which the corpus run needed the solver or found no order.
//! `--max-dead-ends` is the budget per component (1,000, as in `cursor synth`); past it the
//! component goes to the solver.
//!
//! Prints one line per input (verdict, then per ranking: dead ends, dependency graphs explored,
//! hand-overs and seconds of the search, shrinking included) and a summary per verdict. Both
//! rankings must give the same verdict, and every order is checked against every rule.
//!
//! This is test code: it compares two settings of the search and does not link into the tool.

use std::io::{BufRead, BufReader};
use std::process::ExitCode;
use std::time::Instant;

use cursor_core::{analyze_for_synthesis, Options};
use cursor_model::Network;
use cursor_rules::{
    check_sequence, sequence, synthesize_ab_tuned, AbError, AbOptions, AbSearch, AbStats, AbTuning,
};
use cursor_scenarios::{generate, topology, Params, Scenario};

fn usage() -> ExitCode {
    eprintln!("usage: learn_ranking [--max-dead-ends N] [FILE]");
    ExitCode::from(2)
}

/// One search: the verdict (an order or not) and its counters and time.
struct Run {
    order: bool,
    stats: AbStats,
    secs: f64,
}

fn median(mut v: Vec<u64>) -> u64 {
    v.sort_unstable();
    v.get(v.len() / 2).copied().unwrap_or(0)
}

fn main() -> ExitCode {
    let mut budget = Options::default().max_dead_ends;
    let mut file: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--max-dead-ends" {
            let Some(Ok(n)) = args.next().map(|s| s.parse()) else {
                return usage();
            };
            budget = n;
        } else if a.starts_with('-') || file.is_some() {
            return usage();
        } else {
            file = Some(a);
        }
    }
    let reader: Box<dyn BufRead> = match &file {
        Some(path) => match std::fs::File::open(path) {
            Ok(f) => Box::new(BufReader::new(f)),
            Err(e) => {
                eprintln!("{path}: {e}");
                return ExitCode::from(2);
            }
        },
        None => Box::new(std::io::stdin().lock()),
    };
    // Per input: (name, [learnt first off, on]).
    let mut all: Vec<(String, [Run; 2])> = Vec::new();
    for line in reader.lines() {
        let line = match line {
            Ok(l) => l,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(2);
            }
        };
        let q: Vec<&str> = line.split_whitespace().collect();
        if q.is_empty() {
            continue;
        }
        let parsed = (|| {
            let [sc, topo, flows, seed] = q[..] else {
                return None;
            };
            Some((
                sc.parse::<Scenario>().ok()?,
                topo,
                flows.parse().ok()?,
                seed.parse().ok()?,
            ))
        })();
        let Some((sc, topo, flows, seed)) = parsed else {
            eprintln!("not <scenario> <topology> <flows> <seed>: {line}");
            return ExitCode::from(2);
        };
        let name = q.join(" ");
        let params = Params {
            seed,
            flows,
            ..Params::default()
        };
        let net = match topology(topo, seed)
            .and_then(|t| generate(sc, &t, &params))
            .map_err(|e| e.to_string())
            .and_then(|spec| Network::from_spec(&spec).map_err(|e| e.to_string()))
        {
            Ok(net) => net,
            Err(e) => {
                eprintln!("{name}: {e}");
                return ExitCode::FAILURE;
            }
        };
        let an = match analyze_for_synthesis(&net, &Options::default()) {
            Ok(an) => an,
            Err(e) => {
                eprintln!("{name}: {}", e.describe(&net));
                return ExitCode::FAILURE;
            }
        };
        let mut db = an.clauses;
        db.normalize();
        let n = net.num_updates();
        let opts = AbOptions {
            search: AbSearch::Learn,
            max_dead_ends: budget,
            ..AbOptions::default()
        };
        let runs = [false, true].map(|learnt_first| {
            let tuning = AbTuning {
                learnt_first,
                ..AbTuning::default()
            };
            let t0 = Instant::now();
            let r = synthesize_ab_tuned(&db, n, &opts, &tuning);
            let secs = t0.elapsed().as_secs_f64();
            match r {
                Ok(o) => {
                    let check = check_sequence(&db, &sequence(&o.levels), n);
                    assert_eq!(check, Ok(()), "{name}: an order that breaks a rule");
                    Run {
                        order: true,
                        stats: o.stats,
                        secs,
                    }
                }
                Err(AbError::Unsatisfiable { stats, .. }) => Run {
                    order: false,
                    stats: *stats,
                    secs,
                },
                Err(e) => panic!("{name}: {e}"),
            }
        });
        assert_eq!(runs[0].order, runs[1].order, "{name}: the verdicts differ");
        let show = |r: &Run| {
            format!(
                "{} dead ends, {} graphs, {} hand-overs, {:.3} s",
                r.stats.dead_ends,
                r.stats.graphs(),
                r.stats.handoffs,
                r.secs
            )
        };
        println!(
            "{name}: {}; learnt rules like any other: {}; learnt first: {}",
            if runs[0].order { "order" } else { "no order" },
            show(&runs[0]),
            show(&runs[1])
        );
        all.push((name, runs));
    }
    for (verdict, label) in [(true, "with an order"), (false, "without an order")] {
        let of: Vec<&[Run; 2]> = all
            .iter()
            .filter(|(_, r)| r[0].order == verdict)
            .map(|(_, r)| r)
            .collect();
        if of.is_empty() {
            continue;
        }
        println!("{} inputs {label}:", of.len());
        for (i, ranking) in ["learnt rules like any other", "learnt first"]
            .iter()
            .enumerate()
        {
            let dead: Vec<u64> = of.iter().map(|r| r[i].stats.dead_ends).collect();
            println!(
                "  {ranking}: {} hand-overs, {} dead ends (median {}, max {}), {:.2} s",
                of.iter().map(|r| r[i].stats.handoffs).sum::<u32>(),
                dead.iter().sum::<u64>(),
                median(dead.clone()),
                dead.iter().max().unwrap_or(&0),
                of.iter().map(|r| r[i].secs).sum::<f64>()
            );
        }
        let fewer = of
            .iter()
            .filter(|r| r[1].stats.dead_ends < r[0].stats.dead_ends)
            .count();
        let more = of
            .iter()
            .filter(|r| r[1].stats.dead_ends > r[0].stats.dead_ends)
            .count();
        println!(
            "  learnt first needs fewer dead ends on {fewer}, as many on {}, more on {more}",
            of.len() - fewer - more
        );
    }
    ExitCode::SUCCESS
}
