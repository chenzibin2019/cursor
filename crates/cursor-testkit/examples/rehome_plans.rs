//! Which update orders of `fm2mcrr-rehome` are safe: operator plans checked against the rules.
//!
//! ```text
//! cargo run -p cursor-testkit --release --example rehome_plans -- <topology> \
//!     [--seed S] [--plans K] [--threads N] [--csv FILE]
//! ```
//!
//! Generates `fm2mcrr` and `fm2mcrr-rehome` for the same topology and seed (the same layout,
//! sessions and session updates; the second also moves every egress router's eBGP session) and
//! synthesizes both. The rules are exact: a configuration state violates a property iff it
//! violates a rule. So an order passes through an unsafe state iff it breaks a rule, and checking
//! an order is one linear pass over the rules (`cursor_rules::check_sequence`); no routing is
//! computed here. What it prints:
//!
//! - the rules of `fm2mcrr-rehome` by the kinds of update they mention: sessions only, eBGP
//!   only, or both;
//! - fixed plans: the eBGP moves break-before-make; the eBGP moves make-before-break before and
//!   after the order that `cursor` returns for `fm2mcrr`;
//! - `K` random plans of maintenance windows. A random order of the routers; each session
//!   update is done in the window of the first of its two routers (inside a window: client
//!   sessions first, then removals). That order is then repaired into the order closest to it
//!   that satisfies the stringent form of every `fm2mcrr` rule, so the iBGP plan is safe for the
//!   egress routers of `fm2mcrr`. Each is combined with the eBGP moves (make-before-break, one
//!   move at a time) in four ways: all moves after the iBGP plan, all moves before it, each move
//!   right after the window that migrates its old edge router, and each move at a uniformly
//!   random point of the iBGP plan (moves scheduled independently of the iBGP work). The counts
//!   say how many of the `K` combined plans are safe for `fm2mcrr-rehome`.
//!
//! `--csv FILE` also writes the raw data: one row per plan and combination (and one per fixed
//! plan), with whether it is safe and, if not, the rule it breaks (the first in clause order).
//! The counts of the instance are repeated on every row. Columns:
//!
//! - `topology` … `fm2mcrr_rules`: the instance (updates of each scenario, of which eBGP; rules
//!   of `fm2mcrr-rehome` by the kinds of update they mention; rules of `fm2mcrr`);
//! - `plan`: the index of the random plan, or `fixed`; `combination`: the fixed plan's name, or
//!   how the moves are combined with the iBGP plan (`ibgp-then-moves`, `moves-then-ibgp`,
//!   `move-after-old-edge-window`, `move-at-random-point`);
//! - `ibgp_plan_safe_for_fm2mcrr_as_drawn`: 1 if the drawn window plan was already safe for
//!   `fm2mcrr` before the repair (empty for fixed plans);
//! - `safe`: 1 if the plan breaks no rule of `fm2mcrr-rehome`, else 0 and the rule broken: one of
//!   `broken_one_of` must come before the last of `broken_before_last_of` (update ids, separated
//!   by spaces), for `broken_property`.
//!
//! This is test code: it checks orders against the rules and does not link into the tool.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fmt;
use std::io::Write;
use std::process::ExitCode;

use cursor_core::{synthesize, Options};
use cursor_model::{Network, UpdateId};
use cursor_rules::{check_sequence, CheckError, ClauseDb};
use cursor_scenarios::{generate, topology, Params, Rng, Scenario};

fn usage() -> ExitCode {
    eprintln!("usage: rehome_plans <topology> [--seed S] [--plans K] [--threads N] [--csv FILE]");
    ExitCode::from(2)
}

/// `kind-a-b` as `(kind, a, b)`.
fn parts(name: &str) -> (&str, &str, &str) {
    let mut it = name.splitn(3, '-');
    let k = it.next().unwrap_or("");
    let a = it.next().unwrap_or("");
    let b = it.next().unwrap_or("");
    (k, a, b)
}

fn is_ebgp(name: &str) -> bool {
    matches!(parts(name).0, "up" | "down")
}

/// The order closest to `order` that satisfies the stringent form of every clause of `db`
/// (every negative-literal update before every positive-literal one): Kahn's algorithm on the
/// stringent graph with one hub per clause, ties broken by the position in `order`. `None` if
/// the stringent rules are cyclic.
fn repair(order: &[UpdateId], db: &ClauseDb, num_updates: usize) -> Option<Vec<UpdateId>> {
    let hubs = db.len();
    let nodes = num_updates + hubs;
    let mut succ: Vec<Vec<u32>> = vec![Vec::new(); nodes];
    let mut indeg = vec![0u32; nodes];
    for c in 0..hubs {
        let hub = (num_updates + c) as u32;
        let lits = db.clause(c);
        // A clause with both literals of one update is never true and imposes nothing.
        if lits
            .iter()
            .any(|l| l.is_positive() && lits.contains(&l.negated()))
        {
            continue;
        }
        for l in lits {
            let u = l.update();
            if l.is_negative() {
                succ[u as usize].push(hub);
                indeg[hub as usize] += 1;
            } else {
                succ[hub as usize].push(u);
                indeg[u as usize] += 1;
            }
        }
    }
    let mut prio = vec![0u64; nodes];
    for (i, &u) in order.iter().enumerate() {
        prio[u as usize] = i as u64 + 1;
    }
    // Hubs have priority 0: taken as soon as they are free, they never delay an update.
    let mut heap: BinaryHeap<Reverse<(u64, u32)>> = (0..nodes as u32)
        .filter(|&v| indeg[v as usize] == 0)
        .map(|v| Reverse((prio[v as usize], v)))
        .collect();
    let mut out = Vec::with_capacity(num_updates);
    let mut seen = 0;
    while let Some(Reverse((_, v))) = heap.pop() {
        seen += 1;
        if (v as usize) < num_updates {
            out.push(v);
        }
        for &w in &succ[v as usize] {
            indeg[w as usize] -= 1;
            if indeg[w as usize] == 0 {
                heap.push(Reverse((prio[w as usize], w)));
            }
        }
    }
    (seen == nodes).then_some(out)
}

/// A rule that an order breaks: one of `one_of` must come before the last of `before_last_of`.
struct Broken {
    one_of: Vec<String>,
    before_last_of: Vec<String>,
    property: String,
}

impl fmt::Display for Broken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "one of {:?} before the last of {:?} ({})",
            self.one_of, self.before_last_of, self.property
        )
    }
}

/// The rule broken by `seq` (the first in clause order), or `None` if `seq` is safe.
fn broken(net: &Network, db: &ClauseDb, seq: &[UpdateId]) -> Option<Broken> {
    match check_sequence(db, seq, net.num_updates()) {
        Ok(()) => None,
        Err(CheckError::Violated { clause }) => {
            let lits = db.clause(clause);
            let names = |neg: bool| -> Vec<String> {
                lits.iter()
                    .filter(|l| l.is_negative() == neg)
                    .map(|l| net.update_name(l.update()).to_string())
                    .collect()
            };
            let prop = &net.properties[db.provenance(clause) as usize];
            Some(Broken {
                one_of: names(true),
                before_last_of: names(false),
                property: net.describe_property(prop),
            })
        }
        Err(e) => panic!("check_sequence: {e}"),
    }
}

/// A CSV field, quoted when it holds a comma, a quote or a line break.
fn field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

const CSV_HEADER: &str = "topology,seed,routers,updates,ebgp_updates,rules,rules_sessions_only,\
rules_ebgp_only,rules_both,fm2mcrr_updates,fm2mcrr_rules,plan,combination,\
ibgp_plan_safe_for_fm2mcrr_as_drawn,safe,broken_one_of,broken_before_last_of,broken_property";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(topo_spec) = args.first() else {
        return usage();
    };
    let (mut seed, mut plans, mut threads) = (0u64, 300usize, 0usize);
    let mut csv_path: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        let Some(value) = args.get(i + 1) else {
            return usage();
        };
        if args[i] == "--csv" {
            csv_path = Some(value.clone());
            i += 2;
            continue;
        }
        let Ok(v) = value.parse::<u64>() else {
            return usage();
        };
        match args[i].as_str() {
            "--seed" => seed = v,
            "--plans" => plans = v as usize,
            "--threads" => threads = v as usize,
            _ => return usage(),
        }
        i += 2;
    }
    let mut csv = match &csv_path {
        None => None,
        Some(path) => match std::fs::File::create(path) {
            Ok(f) => Some(std::io::BufWriter::new(f)),
            Err(e) => {
                eprintln!("cannot write {path}: {e}");
                return ExitCode::from(1);
            }
        },
    };
    let Ok(topo) = topology(topo_spec, seed) else {
        eprintln!("unknown topology {topo_spec}");
        return ExitCode::from(2);
    };
    let params = Params {
        seed,
        ..Params::default()
    };
    let opts = Options {
        threads,
        ..Options::default()
    };
    let build = |sc| Network::from_spec(&generate(sc, &topo, &params).unwrap()).unwrap();
    let (mc, re) = (build(Scenario::Fm2Mcrr), build(Scenario::Fm2McrrRehome));
    let out_mc = synthesize(&mc, &opts).expect("fm2mcrr has an order");
    let out_re = synthesize(&re, &opts).expect("fm2mcrr-rehome has an order");
    let (k, n) = (mc.num_updates(), re.num_updates());
    // The session updates of both instances are the same, with the same ids (asserted by the
    // tests of cursor-scenarios); the eBGP updates of `re` follow them.
    assert!((0..k as u32).all(|u| mc.update_name(u) == re.update_name(u)));
    assert!((k as u32..n as u32).all(|u| is_ebgp(re.update_name(u))));

    let (mut sessions, mut ebgp, mut mixed) = (0, 0, 0);
    for c in 0..out_re.clauses.len() {
        let lits = out_re.clauses.clause(c);
        let e = lits
            .iter()
            .filter(|l| is_ebgp(re.update_name(l.update())))
            .count();
        match (e, lits.len() - e) {
            (0, _) => sessions += 1,
            (_, 0) => ebgp += 1,
            _ => mixed += 1,
        }
    }
    println!(
        "{topo_spec}, seed {seed}: {} routers; fm2mcrr: {k} updates, {} rules; \
         fm2mcrr-rehome: {n} updates ({} eBGP), {} rules: {sessions} on sessions only, \
         {ebgp} on eBGP only, {mixed} on both",
        re.num_routers(),
        out_mc.clauses.len(),
        n - k,
        out_re.clauses.len(),
    );

    // The eBGP moves, one at a time, in egress order: (up, down) per old edge router.
    let ups: Vec<UpdateId> = (k as u32..n as u32)
        .filter(|&u| parts(re.update_name(u)).0 == "up")
        .collect();
    let moves: Vec<(UpdateId, UpdateId, String)> = ups
        .iter()
        .map(|&up| {
            let (_, new, old) = parts(re.update_name(up));
            let down = (k as u32..n as u32)
                .find(|&u| re.update_name(u) == format!("down-{old}-{new}"))
                .expect("every up has its down");
            (up, down, old.to_string())
        })
        .collect();
    let mbb: Vec<UpdateId> = moves.iter().flat_map(|&(u, d, _)| [u, d]).collect();
    let bbm: Vec<UpdateId> = moves.iter().flat_map(|&(u, d, _)| [d, u]).collect();

    // One CSV row: the instance's counts, then the plan, the combination and the verdict.
    let prefix = format!(
        "{},{seed},{},{n},{},{},{sessions},{ebgp},{mixed},{k},{}",
        field(topo_spec),
        re.num_routers(),
        n - k,
        out_re.clauses.len(),
        out_mc.clauses.len()
    );
    if let Some(w) = csv.as_mut() {
        writeln!(w, "{CSV_HEADER}").expect("write csv");
    }
    let mut row = |plan: &str, combination: &str, drawn: &str, verdict: &Option<Broken>| {
        let Some(w) = csv.as_mut() else {
            return;
        };
        let rule = match verdict {
            None => ",,".to_string(),
            Some(b) => format!(
                "{},{},{}",
                field(&b.one_of.join(" ")),
                field(&b.before_last_of.join(" ")),
                field(&b.property)
            ),
        };
        let safe = u8::from(verdict.is_none());
        writeln!(w, "{prefix},{plan},{combination},{drawn},{safe},{rule}").expect("write csv");
    };
    println!("fixed plans:");
    let fixed: [(&str, &str, Vec<UpdateId>); 4] = [
        (
            "bbm-moves-then-cursor-fm2mcrr",
            "eBGP moves break-before-make, then the fm2mcrr order of cursor",
            [bbm.clone(), out_mc.sequence.clone()].concat(),
        ),
        (
            "cursor-fm2mcrr-then-mbb-moves",
            "the fm2mcrr order of cursor, then the eBGP moves make-before-break",
            [out_mc.sequence.clone(), mbb.clone()].concat(),
        ),
        (
            "mbb-moves-then-cursor-fm2mcrr",
            "the eBGP moves make-before-break, then the fm2mcrr order of cursor",
            [mbb.clone(), out_mc.sequence.clone()].concat(),
        ),
        (
            "cursor-fm2mcrr-rehome",
            "the order of cursor for fm2mcrr-rehome",
            out_re.sequence.clone(),
        ),
    ];
    for (name, label, seq) in &fixed {
        let verdict = broken(&re, &out_re.clauses, seq);
        match &verdict {
            None => println!("  safe    {label}"),
            Some(rule) => println!("  UNSAFE  {label}\n          breaks: {rule}"),
        }
        row("fixed", name, "", &verdict);
    }

    // Random maintenance-window plans.
    let routers: Vec<&str> = re.routers.iter().map(String::as_str).collect();
    let rank_of = |order: &[usize]| {
        let mut rank = vec![0usize; routers.len()];
        for (i, &r) in order.iter().enumerate() {
            rank[r] = i;
        }
        rank
    };
    let id = |name: &str| routers.iter().position(|&r| r == name).unwrap();
    let ends: Vec<(usize, usize)> = (0..k as u32)
        .map(|u| {
            let (_, a, b) = parts(mc.update_name(u));
            (id(a), id(b))
        })
        .collect();
    let mut rng = Rng::new(seed ^ 0x005e_ed0f_9a1a);
    let (mut after, mut before, mut windows, mut anywhere, mut repaired_safe) = (0, 0, 0, 0, 0);
    let mut example: Option<String> = None;
    for plan in 0..plans {
        let mut order: Vec<usize> = (0..routers.len()).collect();
        rng.shuffle(&mut order);
        let rank = rank_of(&order);
        let mut naive: Vec<UpdateId> = (0..k as u32).collect();
        naive.sort_by_key(|&u| {
            let (a, b) = ends[u as usize];
            let kind = usize::from(parts(mc.update_name(u)).0 == "rm");
            (rank[a].min(rank[b]), kind, u)
        });
        let ibgp = repair(&naive, &out_mc.clauses, k).expect("fm2mcrr rules are acyclic");
        assert!(check_sequence(&out_mc.clauses, &ibgp, k).is_ok());
        let drawn_safe = check_sequence(&out_mc.clauses, &naive, k).is_ok();
        repaired_safe += usize::from(drawn_safe);
        let drawn = u8::from(drawn_safe).to_string();
        let plan = plan.to_string();

        let a = [ibgp.clone(), mbb.clone()].concat();
        let verdict = broken(&re, &out_re.clauses, &a);
        after += usize::from(verdict.is_none());
        row(&plan, "ibgp-then-moves", &drawn, &verdict);
        let b = [mbb.clone(), ibgp.clone()].concat();
        let verdict = broken(&re, &out_re.clauses, &b);
        match &verdict {
            None => before += 1,
            Some(rule) => {
                example.get_or_insert(rule.to_string());
            }
        }
        row(&plan, "moves-then-ibgp", &drawn, &verdict);
        // Each move right after the last session update that touches its old edge router.
        let mut last = vec![None; routers.len()];
        for (i, &u) in ibgp.iter().enumerate() {
            let (x, y) = ends[u as usize];
            last[x] = Some(i);
            last[y] = Some(i);
        }
        let mut c = Vec::with_capacity(n);
        let mut pending: Vec<(Option<usize>, UpdateId, UpdateId)> = moves
            .iter()
            .map(|(u, d, old)| (last[id(old)], *u, *d))
            .collect();
        pending.sort();
        let mut next = 0;
        while next < pending.len() && pending[next].0.is_none() {
            c.extend([pending[next].1, pending[next].2]);
            next += 1;
        }
        for (i, &u) in ibgp.iter().enumerate() {
            c.push(u);
            while next < pending.len() && pending[next].0 == Some(i) {
                c.extend([pending[next].1, pending[next].2]);
                next += 1;
            }
        }
        let verdict = broken(&re, &out_re.clauses, &c);
        windows += usize::from(verdict.is_none());
        row(&plan, "move-after-old-edge-window", &drawn, &verdict);
        // Each move at a random point: `at[j]` session updates come before move `j`.
        let mut at: Vec<(usize, usize)> = (0..moves.len())
            .map(|j| (rng.below(k as u64 + 1) as usize, j))
            .collect();
        at.sort();
        let mut d = Vec::with_capacity(n);
        let mut next = 0;
        for (i, u) in ibgp.iter().map(Some).chain([None]).enumerate() {
            while next < at.len() && at[next].0 == i {
                let (up, dn, _) = &moves[at[next].1];
                d.extend([*up, *dn]);
                next += 1;
            }
            d.extend(u);
        }
        let verdict = broken(&re, &out_re.clauses, &d);
        anywhere += usize::from(verdict.is_none());
        row(&plan, "move-at-random-point", &drawn, &verdict);
    }
    if let Some(w) = csv.as_mut() {
        w.flush().expect("write csv");
    }
    println!(
        "{plans} random maintenance-window plans for the sessions: {repaired_safe} safe for \
         fm2mcrr as drawn; each repaired to satisfy every fm2mcrr rule, then combined with the \
         eBGP moves (make-before-break). Safe for fm2mcrr-rehome:"
    );
    println!("  {after:>5} of {plans}  sessions first, then the eBGP moves");
    println!("  {before:>5} of {plans}  the eBGP moves first, then the sessions");
    println!("  {windows:>5} of {plans}  each eBGP move right after its old edge router's window");
    println!("  {anywhere:>5} of {plans}  each eBGP move at a random point of the session plan");
    if let Some(rule) = example {
        println!("  a rule broken by the second kind: {rule}");
    }
    ExitCode::SUCCESS
}
