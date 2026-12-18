//! The two searches of the fallback on stored rule sets, timed in-process.
//!
//! ```text
//! cargo run -p cursor-testkit --release --example fallback_bench -- dump INPUTS DIR
//! cargo run -p cursor-testkit --release --example fallback_bench -- run DIR [--reps R]
//!     [--filter TEXT] [--search solver,learn] [--max-dead-ends N] [--tsv FILE]
//! ```
//!
//! `dump` reads inputs, one per line as `<scenario> <topology> <flows> <seed> [flags]` (the
//! parameters of `cursor gen`; flows `-` for the default, flags comma-separated among
//! `primary-prefix`, `waypoints-only`, `shared-prefix` and `directed-updates`), generates and
//! analyses each as `cursor synth` does, and writes its normalized rules to `DIR/<name>.rules`
//! (little-endian u32: number of updates, number of clauses, then per clause its length and its
//! literals' raw values). The analysis runs once per input; `run` then times only
//! `synthesize_ab`, the part of `cursor synth` that the fallback's time (`--summary`) measures.
//!
//! `run` searches every stored rule set with each search, `--reps` rounds (3), the search that
//! goes first alternating, and prints per input the verdict and the median time of each search,
//! then the totals. Both searches must give the same verdict, and every order is checked against
//! every rule.
//!
//! This is test code: it measures the library and does not link into the tool.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use cursor_core::{analyze_for_synthesis, Options};
use cursor_model::Network;
use cursor_rules::{
    check_sequence, sequence, synthesize_ab, AbError, AbOptions, AbSearch, AbStats, ClauseDb, Lit,
};
use cursor_scenarios::{generate, topology, Params, Scenario};

fn usage() -> ExitCode {
    eprintln!(
        "usage: fallback_bench dump INPUTS DIR\n       fallback_bench run DIR [--reps R] \
         [--filter TEXT] [--search solver,learn] [--max-dead-ends N] [--tsv FILE]"
    );
    ExitCode::from(2)
}

fn file_name(line: &str) -> String {
    line.split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .replace([':', '/'], "-")
}

fn dump(inputs: &str, dir: &Path) -> ExitCode {
    let f = match std::fs::File::open(inputs) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{inputs}: {e}");
            return ExitCode::from(2);
        }
    };
    std::fs::create_dir_all(dir).expect("create the output directory");
    for line in BufReader::new(f).lines() {
        let line = line.expect("read a line");
        let q: Vec<&str> = line.split_whitespace().collect();
        if q.is_empty() {
            continue;
        }
        let (sc, topo, flows, seed, flags) = match q[..] {
            [sc, topo, flows, seed] => (sc, topo, flows, seed, ""),
            [sc, topo, flows, seed, flags] => (sc, topo, flows, seed, flags),
            _ => {
                eprintln!("not <scenario> <topology> <flows> <seed> [flags]: {line}");
                return ExitCode::from(2);
            }
        };
        let path = dir.join(format!("{}.rules", file_name(&line)));
        if path.exists() {
            continue;
        }
        let sc: Scenario = sc.parse().expect("a scenario");
        let seed: u64 = seed.parse().expect("a seed");
        let mut params = Params {
            seed,
            ..Params::default()
        };
        if flows != "-" {
            params.flows = flows.parse().expect("a flow count");
        }
        for flag in flags.split(',').filter(|f| !f.is_empty()) {
            match flag {
                "primary-prefix" => params.primary_prefix = true,
                "waypoints-only" => params.waypoints_only = true,
                "shared-prefix" => params.shared_prefix = true,
                "directed-updates" => params.directed_updates = true,
                _ => {
                    eprintln!("unknown flag {flag}: {line}");
                    return ExitCode::from(2);
                }
            }
        }
        let t0 = Instant::now();
        let spec = topology(topo, seed)
            .and_then(|t| generate(sc, &t, &params))
            .expect("generate");
        let net = Network::from_spec(&spec).expect("a valid network");
        let an = match analyze_for_synthesis(&net, &Options::default()) {
            Ok(an) => an,
            Err(e) => {
                eprintln!("{line}: {}", e.describe(&net));
                continue;
            }
        };
        let mut db = an.clauses;
        db.normalize();
        let n = net.num_updates();
        let mut out: Vec<u8> = Vec::new();
        let mut put = |v: u32| out.extend_from_slice(&v.to_le_bytes());
        put(n as u32);
        put(db.len() as u32);
        for c in 0..db.len() {
            let lits = db.clause(c);
            put(lits.len() as u32);
            for l in lits {
                put(l.raw());
            }
        }
        std::fs::File::create(&path)
            .and_then(|mut f| f.write_all(&out))
            .expect("write the rules");
        eprintln!(
            "{line}: {n} updates, {} rules, analysed in {:.2} s",
            db.len(),
            t0.elapsed().as_secs_f64()
        );
    }
    ExitCode::SUCCESS
}

fn load(path: &Path) -> (ClauseDb, usize) {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|mut f| f.read_to_end(&mut bytes))
        .expect("read the rules");
    let mut words = bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
    let mut next = || words.next().expect("a truncated rules file");
    let n = next() as usize;
    let m = next() as usize;
    let mut db = ClauseDb::new();
    let mut lits = Vec::new();
    for c in 0..m {
        let len = next() as usize;
        lits.clear();
        lits.extend((0..len).map(|_| Lit::from_raw(next())));
        db.push(&lits, c as u32);
    }
    (db, n)
}

/// One search: the verdict, counters and time.
struct Run {
    order: bool,
    stats: AbStats,
    secs: f64,
    /// FNV-1a of the result: the levels, or the rules of the proof.
    digest: u64,
}

fn fnv(h: &mut u64, x: u64) {
    for b in x.to_le_bytes() {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(0x100000001b3);
    }
}

fn search(db: &ClauseDb, n: usize, s: AbSearch, max_dead_ends: u64, name: &str) -> Run {
    let opts = AbOptions {
        search: s,
        max_dead_ends,
        ..AbOptions::default()
    };
    let t0 = Instant::now();
    let r = synthesize_ab(db, n, &opts);
    let secs = t0.elapsed().as_secs_f64();
    match r {
        Ok(o) => {
            let seq = sequence(&o.levels);
            let check = check_sequence(db, &seq, n);
            assert_eq!(check, Ok(()), "{name}: an order that breaks a rule");
            let mut digest = 0xcbf29ce484222325u64;
            for lv in &o.levels.levels {
                fnv(&mut digest, lv.len() as u64);
                for &u in lv {
                    fnv(&mut digest, u64::from(u));
                }
            }
            Run {
                order: true,
                stats: o.stats,
                secs,
                digest,
            }
        }
        Err(AbError::Unsatisfiable {
            stats,
            clauses,
            minimal,
        }) => {
            let mut digest = 0xcbf29ce484222325u64;
            fnv(&mut digest, u64::from(minimal));
            for c in clauses {
                fnv(&mut digest, c as u64);
            }
            Run {
                order: false,
                stats: *stats,
                secs,
                digest,
            }
        }
        Err(e) => panic!("{name}: {e}"),
    }
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).expect("no NaN"));
    v[v.len() / 2]
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("dump") if args.len() == 3 => return dump(&args[1], Path::new(&args[2])),
        Some("run") if args.len() >= 2 => {}
        _ => return usage(),
    }
    let dir = PathBuf::from(&args[1]);
    let mut reps = 3usize;
    let mut filter: Option<String> = None;
    let mut searches = vec![AbSearch::Solver, AbSearch::Learn];
    let mut max_dead_ends = Options::default().max_dead_ends;
    let mut tsv: Option<String> = None;
    let mut it = args[2..].iter();
    while let Some(a) = it.next() {
        let Some(v) = it.next() else {
            return usage();
        };
        match a.as_str() {
            "--reps" => reps = v.parse().expect("a number"),
            "--filter" => filter = Some(v.clone()),
            "--max-dead-ends" => max_dead_ends = v.parse().expect("a number"),
            "--tsv" => tsv = Some(v.clone()),
            "--search" => {
                searches = v
                    .split(',')
                    .map(|s| match s {
                        "solver" => AbSearch::Solver,
                        "learn" => AbSearch::Learn,
                        _ => panic!("unknown search {s}"),
                    })
                    .collect()
            }
            _ => return usage(),
        }
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("read the directory")
        .map(|e| e.expect("an entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "rules"))
        .filter(|p| {
            filter
                .as_ref()
                .is_none_or(|f| p.to_string_lossy().contains(f.as_str()))
        })
        .collect();
    files.sort();
    let mut out = tsv.map(|p| std::fs::File::create(p).expect("create the TSV"));
    if let Some(f) = out.as_mut() {
        writeln!(
            f,
            "input\tupdates\trules\tverdict\tsolver_ms\tlearn_ms\tdead_ends\thandoffs\t\
             candidates\tsolver_rounds\tcomponents\tlargest_updates\tlargest_rules\t\
             solver_digest\tlearn_digest"
        )
        .expect("write");
    }
    let mut totals = vec![0.0f64; searches.len()];
    let (mut faster, mut slower) = (0usize, 0usize);
    for path in &files {
        let name = path
            .file_stem()
            .expect("a name")
            .to_string_lossy()
            .to_string();
        let (db, n) = load(path);
        let mut times: Vec<Vec<f64>> = vec![Vec::new(); searches.len()];
        let mut first: Vec<Option<Run>> = (0..searches.len()).map(|_| None).collect();
        for r in 0..reps {
            let order: Vec<usize> = if r % 2 == 0 {
                (0..searches.len()).collect()
            } else {
                (0..searches.len()).rev().collect()
            };
            for i in order {
                let run = search(&db, n, searches[i], max_dead_ends, &name);
                times[i].push(run.secs);
                if first[i].is_none() {
                    first[i] = Some(run);
                }
            }
        }
        let runs: Vec<Run> = first.into_iter().map(|r| r.expect("a run")).collect();
        let verdict = runs[0].order;
        assert!(
            runs.iter().all(|r| r.order == verdict),
            "{name}: the verdicts differ"
        );
        let med: Vec<f64> = times.into_iter().map(median).collect();
        for (t, m) in totals.iter_mut().zip(&med) {
            *t += m;
        }
        let learn = searches.iter().position(|&s| s == AbSearch::Learn);
        let solver = searches.iter().position(|&s| s == AbSearch::Solver);
        let (ls, ss) = (
            learn.map(|i| &runs[i].stats),
            solver.map(|i| &runs[i].stats),
        );
        if let (Some(l), Some(s)) = (learn, solver) {
            if med[l] * 1.4 < med[s] {
                faster += 1;
            } else if med[l] > med[s] * 1.4 {
                slower += 1;
            }
        }
        let ms = |i: Option<usize>| i.map_or("-".to_string(), |i| format!("{:.3}", med[i] * 1e3));
        println!(
            "{name}\t{}\tsolver {} ms\tlearn {} ms\tdead ends {}\thand-overs {}\tlearnt {}\t\
             rounds {}\tactivated {}\tsolver rounds {}\tsolver conflicts {}\tsolver rules {}",
            if verdict { "order" } else { "none" },
            ms(solver),
            ms(learn),
            ls.map_or(0, |s| s.dead_ends),
            ls.map_or(0, |s| s.handoffs),
            ls.map_or(0, |s| s.learnt_rules),
            ls.map_or(0, |s| s.learn_rounds),
            ls.map_or(0, |s| s.activated_rules),
            ss.map_or(0, |s| s.solver_rounds),
            ss.map_or(0, |s| s.conflicts),
            ss.map_or(0, |s| s.solver_rules),
        );
        if let Some(f) = out.as_mut() {
            writeln!(
                f,
                "{name}\t{n}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                db.len(),
                if verdict { "order" } else { "none" },
                ms(solver),
                ms(learn),
                ls.map_or(0, |s| s.dead_ends),
                ls.map_or(0, |s| s.handoffs),
                ls.map_or(0, |s| s.candidates),
                ss.map_or(0, |s| s.solver_rounds),
                runs[0].stats.components,
                runs[0].stats.largest_updates,
                runs[0].stats.largest_clauses,
                solver.map_or("-".to_string(), |i| format!("{:016x}", runs[i].digest)),
                learn.map_or("-".to_string(), |i| format!("{:016x}", runs[i].digest)),
            )
            .expect("write");
        }
    }
    for (s, t) in searches.iter().zip(&totals) {
        println!("total {s:?}: {:.1} ms", t * 1e3);
    }
    println!(
        "{} inputs; learn faster by over 1.4x on {faster}, slower by over 1.4x on {slower}",
        files.len()
    );
    ExitCode::SUCCESS
}
