//! `cursor synth`: reads an instance, runs the pipeline, writes the order as JSON
//! (design.md, sections 10 and 12).

use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use clap::{Args, ValueEnum};
use cursor_core::igp::VarOrder;
use cursor_core::pipeline::{
    synthesize_with, Corner, Error, FallbackStats, Options, Output, UnsafeInstance,
};
use cursor_core::rules::{write_smt2, AbSearch, ClauseDb, Lit};
use cursor_core::sym::CoverOrder;
use cursor_model::{Network, Spec};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::{exit, io, Failure};

const AFTER_HELP: &str = "\
Ordering: the level-based synthesis on the stringent rules first; when those are cyclic, an
exact search on the order rules themselves (the fallback), which finds an order or proves that
none exists.

Output (one JSON object, compact):
  updates     number of updates
  rules       number of normalized order rules
  levels      the updates grouped into levels; apply level 0 first, any order inside a level
              (with the fallback: the layers of the order the exact search found, with the
              same guarantee)
  sequence    the levels concatenated: one safe order
  fallback    only when the fallback found the order: its deterministic counters, from the
              rules to what the solver was given (rule_updates, components, component_updates,
              component_rules, greedy_components, solver_components, solver_updates,
              solver_rules, solver_rounds, conflicts); with the learn search (the default)
              also `learn`: the dependency graphs explored before the order (graphs, decomposed,
              candidates) and the learn search's counters (learn_components, dead_ends,
              learnt_rules, learnt_a_updates, learnt_b_updates, proof_rules, handoffs,
              learn_rounds, activated_rules, mirrored)
  rule_list   with --rules: each rule says one of `one_of` must be applied before the last
              of `before_last_of`, with the property instance behind it
  stats       with --stats: engine counters and phase times (`fallback` with all counters of
              the exact search and its time), and the times of the CLI's own phases (read,
              parse, lower, synthesize, write), all times in seconds
Everything except `stats` is identical for any --threads.

Exit codes:
  0  success
  1  any other failure: unreadable input, invalid JSON, invalid model, unsupported input,
     cube, BDD node or conflict budget exceeded (--max-cubes, --max-nodes, --max-conflicts),
     unwritable output or --smt2 file
  2  usage error (malformed command line)
  3  the initial or the target configuration violates a property
  4  with --no-fallback: the stringent rules are cyclic, so the level-based synthesis finds
     no order (a safe order may still exist)
  5  no order of the updates keeps every intermediate configuration safe; the message names
     order rules that exclude each other";

/// Synthesize a safe update order for an instance (a JSON network model, as written by `cursor
/// gen`).
#[derive(Args, Debug)]
#[command(after_help = AFTER_HELP)]
pub struct SynthArgs {
    /// The instance file, or `-` for standard input.
    #[arg(value_name = "FILE | -")]
    pub input: PathBuf,
    /// Worker threads; 0 means one per core. The fallback uses at most 8, on large rule sets.
    #[arg(long, value_name = "N", default_value_t = Options::default().threads)]
    pub threads: usize,
    /// One next hop per router (the lowest link, or the first eBGP neighbour) instead of equal-cost
    /// multi-path forwarding.
    #[arg(long)]
    pub no_ecmp: bool,
    /// Largest number of cubes the violation of one property instance may have.
    #[arg(long, value_name = "N", default_value_t = Options::default().max_cubes_per_property)]
    pub max_cubes: usize,
    /// Largest number of live BDD nodes one task may hold (a task: the properties towards one
    /// IGP destination, or the BGP prefixes announced by the same routers); no BDD manager ever
    /// holds more than twice this.
    #[arg(long, value_name = "N", default_value_t = Options::default().max_bdd_nodes)]
    pub max_nodes: usize,
    /// Compute every waypoint instance towards a prefix exactly. By default such an instance
    /// is skipped when the clauses of the other instances already cover the states in which its
    /// selected route leaves through another egress (a superset of its violation); it then
    /// adds no rule. The order is safe either way; the rules reported can differ.
    #[arg(long)]
    pub no_skip_covered: bool,
    /// Read a waypoint property towards a prefix that the waypoint router announces as "the
    /// source selects the waypoint as egress"; the path to the egress is then not examined. This
    /// is stronger than the default reading (the forwarding path to the selected egress
    /// traverses the waypoint): an order found with it is also safe under the default reading,
    /// but a property can be violated at an end (exit code 3) where the default reading is not.
    /// No effect in a network with eBGP sessions between its routers.
    #[arg(long)]
    pub egress_waypoints: bool,
    /// Level-based synthesis only: when the stringent rules are cyclic, stop with exit code 4
    /// instead of searching exactly on the order rules.
    #[arg(long)]
    pub no_fallback: bool,
    /// Largest number of conflicts the CDCL solver of the exact search may spend (with
    /// --fallback-search solver, or on a component that the learn search hands over); 0 means no
    /// limit.
    #[arg(long, value_name = "N", default_value_t = Options::default().max_conflicts)]
    pub max_conflicts: u64,
    /// How the fallback goes on when the greedy order of a cyclic component is stuck: `learn`
    /// (the default) runs the level-based synthesis's own loop on the order rules and learns a
    /// new rule at every dead end, with the solver only when --max-dead-ends runs out; `solver`
    /// gives the CDCL solver the rules that the candidate order violates (the paper's SMT
    /// fallback). Both are exact and give the same verdicts. Given explicitly, --summary adds a
    /// `search` line.
    #[arg(long, value_name = "SEARCH", value_enum)]
    pub fallback_search: Option<FallbackSearch>,
    /// Dead ends per cyclic component that the learn search may meet before the solver takes
    /// over from its last candidate order; 0 means no limit.
    #[arg(long, value_name = "N", default_value_t = Options::default().max_dead_ends)]
    pub max_dead_ends: u64,
    /// Order of the BDD variables in the IGP and eBGP runs; the rules describe the same states
    /// either way, their number can differ. `boundary` applies to the runs with targets (the
    /// label DAGs of properties); runs without targets allocate on first use under either value.
    #[arg(long, value_name = "ORDER", value_enum, default_value_t = IgpOrder::Boundary)]
    pub igp_order: IgpOrder,
    /// Run every IGP run on all the updates in its cost corridor, without refining the update
    /// set to those on shortest paths from its sources; the rules describe the same states
    /// either way.
    #[arg(long)]
    pub no_igp_refine: bool,
    /// Variable order in which the cover of a violation is extracted: `weight` rebuilds a large
    /// violation with its most influential variables on top when that keeps it small; the
    /// rules describe the same states either way, their number can differ.
    #[arg(long, value_name = "ORDER", value_enum, default_value_t = CoverOrderArg::Weight)]
    pub cover_order: CoverOrderArg,
    /// Extract the cover of every violation in the cover manager, also when it depends on at
    /// most six variables (whose cover is computed on truth tables by default); the cubes are
    /// the same either way, only the time differs.
    #[arg(long)]
    pub no_small_covers: bool,
    /// Write the order rules as an SMT-LIB 2 script (QF_IDL, satisfiable iff a safe order
    /// exists) to FILE, whenever the rules were derived, whatever the ordering then gives.
    #[arg(long, value_name = "FILE")]
    pub smt2: Option<PathBuf>,
    /// Add a `stats` object with counters and phase times.
    #[arg(long)]
    pub stats: bool,
    /// Add `rule_list`, the normalized order rules with the property behind each.
    #[arg(long)]
    pub rules: bool,
    /// Also print one tab-separated line to standard error: `summary`, routers, updates,
    /// rules, levels, exit code, synthesis wall time in seconds; then what the fallback did
    /// (`-` it did not run, `decomposition`, `greedy`, `learn` or `solver`: the step that
    /// settled the order, `none`: no safe order, `budget`), and its rule_updates,
    /// component_updates, component_rules, solver_updates, solver_rules, conflicts and time in
    /// seconds. With --fallback-search, a second line: `search`, the search (`solver` or
    /// `learn`), the dependency graphs explored before the order or the proof of none (graphs,
    /// decomposed, candidates), solver rounds, then the learn search's dead ends, learnt rules,
    /// updates in their one_of and before_last_of sides, proof rules, hand-overs to the solver,
    /// rounds (full orders that broke a rule not active yet), the rules they activated and the
    /// components on which the mirrored direction ran. `-` where unknown or not applicable.
    #[arg(long)]
    pub summary: bool,
    /// Write the result to FILE instead of standard output.
    #[arg(short = 'o', long = "output", value_name = "FILE")]
    pub output: Option<PathBuf>,
}

/// `--igp-order`: the values of [`VarOrder`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum IgpOrder {
    /// Allocated when the run first meets the update, newest on top
    FirstUse,
    /// Computed before each run with targets from the updates it can meet
    Boundary,
}

impl From<IgpOrder> for VarOrder {
    fn from(o: IgpOrder) -> VarOrder {
        match o {
            IgpOrder::FirstUse => VarOrder::FirstUse,
            IgpOrder::Boundary => VarOrder::Boundary,
        }
    }
}

/// `--fallback-search`: the values of [`AbSearch`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum FallbackSearch {
    /// The CDCL solver on the rules that the candidate order violates
    Solver,
    /// Kahn's loop on the order rules, learning a rule at every dead end
    Learn,
}

impl From<FallbackSearch> for AbSearch {
    fn from(s: FallbackSearch) -> AbSearch {
        match s {
            FallbackSearch::Solver => AbSearch::Solver,
            FallbackSearch::Learn => AbSearch::Learn,
        }
    }
}

/// `--cover-order`: the values of [`CoverOrder`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum CoverOrderArg {
    /// The variable order of the task's run
    Same,
    /// Decreasing variable weight, for large violations
    Weight,
}

impl From<CoverOrderArg> for CoverOrder {
    fn from(o: CoverOrderArg) -> CoverOrder {
        match o {
            CoverOrderArg::Same => CoverOrder::Same,
            CoverOrderArg::Weight => CoverOrder::Weight,
        }
    }
}

/// What `--summary` reports; filled in as far as the run got.
#[derive(Default)]
struct Summary {
    routers: Option<usize>,
    updates: Option<usize>,
    rules: Option<usize>,
    levels: Option<usize>,
    synthesize: Option<Duration>,
    /// What the fallback did, and its counters, when it ran.
    fallback: Option<(&'static str, FallbackStats)>,
}

/// The step that settled an order found by the fallback.
fn settled_by(f: &FallbackStats) -> &'static str {
    if f.components == 0 {
        "decomposition"
    } else if f.solver_components > 0 {
        "solver"
    } else if f.learn.is_some_and(|l| l.learn_components > 0) {
        "learn"
    } else {
        "greedy"
    }
}

/// Runs `cursor synth`.
pub fn run(args: &SynthArgs) -> Result<(), Failure> {
    let mut summary = Summary::default();
    let result = run_inner(args, &mut summary);
    if args.summary {
        let opt = |v: Option<usize>| v.map_or_else(|| "-".to_string(), |v| v.to_string());
        let secs = |d: Option<Duration>| {
            d.map_or_else(|| "-".to_string(), |d| format!("{:.6}", d.as_secs_f64()))
        };
        let code = result.as_ref().map_or_else(|f| f.code, |_| exit::OK);
        let fallback = match &summary.fallback {
            None => vec!["-".to_string(); 8],
            Some((what, f)) => vec![
                what.to_string(),
                f.rule_updates.to_string(),
                f.component_updates.to_string(),
                f.component_rules.to_string(),
                f.solver_updates.to_string(),
                f.solver_rules.to_string(),
                f.conflicts.to_string(),
                secs(Some(f.time)),
            ],
        };
        eprintln!(
            "summary\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            opt(summary.routers),
            opt(summary.updates),
            opt(summary.rules),
            opt(summary.levels),
            code,
            secs(summary.synthesize),
            fallback.join("\t"),
        );
        if let Some(search) = args.fallback_search {
            let name = match search {
                FallbackSearch::Solver => "solver",
                FallbackSearch::Learn => "learn",
            };
            let fields = match &summary.fallback {
                None => vec!["-".to_string(); 13],
                Some((_, f)) => {
                    let l = f.learn.unwrap_or_default();
                    let learn = |v: u64| {
                        if f.learn.is_some() {
                            v.to_string()
                        } else {
                            "-".to_string()
                        }
                    };
                    vec![
                        f.graphs.to_string(),
                        f.decomposed.to_string(),
                        f.candidates.to_string(),
                        f.solver_rounds.to_string(),
                        learn(l.dead_ends),
                        learn(l.learnt_rules),
                        learn(l.learnt_a_updates),
                        learn(l.learnt_b_updates),
                        learn(l.proof_rules),
                        learn(u64::from(l.handoffs)),
                        learn(l.learn_rounds),
                        learn(l.activated_rules),
                        learn(u64::from(l.mirrored)),
                    ]
                }
            };
            eprintln!("search\t{name}\t{}", fields.join("\t"));
        }
    }
    result
}

fn run_inner(args: &SynthArgs, summary: &mut Summary) -> Result<(), Failure> {
    let name = io::display_name(&args.input, "standard input");

    let t = Instant::now();
    let text = io::read_input(&args.input)?;
    let time_read = t.elapsed();

    let t = Instant::now();
    let spec = Spec::from_json(&text)
        .map_err(|e| Failure::other(format!("{name} is not a valid instance: {e}")))?;
    drop(text);
    let time_parse = t.elapsed();

    let t = Instant::now();
    let net = Network::from_spec(&spec)
        .map_err(|e| Failure::other(format!("{name} is not a valid model: {e}")))?;
    drop(spec);
    let time_lower = t.elapsed();
    summary.routers = Some(net.num_routers());
    summary.updates = Some(net.num_updates());

    let opts = Options {
        threads: args.threads,
        ecmp: !args.no_ecmp,
        max_cubes_per_property: args.max_cubes,
        max_bdd_nodes: args.max_nodes,
        skip_covered: !args.no_skip_covered,
        egress_waypoints: args.egress_waypoints,
        fallback: !args.no_fallback,
        max_conflicts: args.max_conflicts,
        fallback_search: args
            .fallback_search
            .map_or(Options::default().fallback_search, AbSearch::from),
        max_dead_ends: args.max_dead_ends,
        igp_order: args.igp_order.into(),
        igp_refine: !args.no_igp_refine,
        cover_order: args.cover_order.into(),
        small_covers: !args.no_small_covers,
    };
    let mut rules = None;
    let mut smt2_result = Ok(());
    let t = Instant::now();
    let result = synthesize_with(&net, &opts, &mut |db| {
        rules = Some(db.len());
        if let Some(path) = &args.smt2 {
            smt2_result = write_rules_smt2(&net, db, path);
        }
    });
    let time_synthesize = t.elapsed();
    summary.synthesize = Some(time_synthesize);
    summary.rules = rules;
    summary.fallback = match &result {
        Ok(out) => out.stats.fallback.map(|f| (settled_by(&f), f)),
        Err(Error::NoSafeOrder { fallback, .. }) => Some(("none", **fallback)),
        Err(Error::SearchBudget { fallback, .. }) => Some(("budget", **fallback)),
        Err(_) => None,
    };
    smt2_result?;
    let out = result.map_err(|e| failure(&net, &e))?;
    summary.levels = Some(out.levels.len());

    let t = Instant::now();
    let mut bytes = render(&net, &out, args.rules);
    let time_write = t.elapsed();

    if args.stats {
        let mut stats = seconds(serde_json::to_value(out.stats).expect("stats serialize"));
        if let Value::Object(map) = &mut stats {
            for (key, d) in [
                ("time_read", time_read),
                ("time_parse", time_parse),
                ("time_lower", time_lower),
                ("time_synthesize", time_synthesize),
                ("time_write", time_write),
            ] {
                map.insert(key.to_string(), Value::from(d.as_secs_f64()));
            }
        }
        // `stats` goes last so that everything before it is the same bytes as without it.
        let closing = bytes.pop();
        debug_assert_eq!(closing, Some(b'}'));
        bytes.extend_from_slice(b",\"stats\":");
        serde_json::to_writer(&mut bytes, &stats).expect("stats serialize");
        bytes.push(b'}');
    }
    bytes.push(b'\n');
    io::write_output(args.output.as_deref(), &bytes)
}

/// Writes the normalized rules as an SMT-LIB 2 script with update names in the comments.
fn write_rules_smt2(net: &Network, db: &ClauseDb, path: &Path) -> Result<(), Failure> {
    let name = io::display_name(path, "standard output");
    let fail = |e: std::io::Error| Failure::other(format!("cannot write {name}: {e}"));
    let mut out = BufWriter::new(File::create(path).map_err(fail)?);
    write_smt2(
        db,
        net.num_updates(),
        &|u| net.update_name(u).to_string(),
        &mut out,
    )
    .map_err(fail)?;
    out.flush().map_err(fail)
}

#[derive(Serialize)]
struct Report<'a> {
    updates: usize,
    rules: usize,
    levels: Vec<Vec<&'a str>>,
    sequence: Vec<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fallback: Option<FallbackReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rule_list: Option<Vec<Rule<'a>>>,
}

/// The deterministic counters of the fallback, in funnel order; the time and the solver's
/// work counters stay in `stats`, so that the result is the same for any thread count.
#[derive(Serialize)]
struct FallbackReport {
    rule_updates: u64,
    components: u32,
    component_updates: u64,
    component_rules: u64,
    greedy_components: u32,
    solver_components: u32,
    solver_updates: u64,
    solver_rules: u64,
    solver_rounds: u64,
    conflicts: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    learn: Option<LearnReport>,
}

/// The learn search's deterministic counters: the dependency graphs explored before the order
/// (the stringent graph, the decomposed one when it differs, the candidate orders) and what
/// was learnt.
#[derive(Serialize)]
struct LearnReport {
    graphs: u64,
    decomposed: u32,
    candidates: u64,
    learn_components: u32,
    dead_ends: u64,
    learnt_rules: u64,
    learnt_a_updates: u64,
    learnt_b_updates: u64,
    proof_rules: u64,
    handoffs: u32,
    learn_rounds: u64,
    activated_rules: u64,
    mirrored: u32,
}

impl From<&FallbackStats> for FallbackReport {
    fn from(f: &FallbackStats) -> Self {
        FallbackReport {
            rule_updates: f.rule_updates,
            components: f.components,
            component_updates: f.component_updates,
            component_rules: f.component_rules,
            greedy_components: f.greedy_components,
            solver_components: f.solver_components,
            solver_updates: f.solver_updates,
            solver_rules: f.solver_rules,
            solver_rounds: f.solver_rounds,
            conflicts: f.conflicts,
            learn: f.learn.map(|l| LearnReport {
                graphs: f.graphs,
                decomposed: f.decomposed,
                candidates: f.candidates,
                learn_components: l.learn_components,
                dead_ends: l.dead_ends,
                learnt_rules: l.learnt_rules,
                learnt_a_updates: l.learnt_a_updates,
                learnt_b_updates: l.learnt_b_updates,
                proof_rules: l.proof_rules,
                handoffs: l.handoffs,
                learn_rounds: l.learn_rounds,
                activated_rules: l.activated_rules,
                mirrored: l.mirrored,
            }),
        }
    }
}

#[derive(Serialize)]
struct Rule<'a> {
    one_of: Vec<&'a str>,
    before_last_of: Vec<&'a str>,
    property: &'a str,
}

/// The result object without `stats`, compact, without the final newline.
fn render(net: &Network, out: &Output, with_rules: bool) -> Vec<u8> {
    let names = |ids: &[u32]| -> Vec<&str> { ids.iter().map(|&u| net.update_name(u)).collect() };
    // Many clauses share one property instance; describe each instance once.
    let descriptions: Vec<String> = if with_rules {
        let mut used = vec![false; net.properties.len()];
        for (_, p) in out.clauses.iter() {
            used[p as usize] = true;
        }
        net.properties
            .iter()
            .zip(&used)
            .map(|(p, &u)| {
                if u {
                    net.describe_property(p)
                } else {
                    String::new()
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    let rule_list = with_rules.then(|| {
        out.clauses
            .iter()
            .map(|(lits, prov)| {
                let (one_of, before_last_of) = split_clause(net, lits);
                Rule {
                    one_of,
                    before_last_of,
                    property: &descriptions[prov as usize],
                }
            })
            .collect()
    });
    let report = Report {
        updates: net.num_updates(),
        rules: out.clauses.len(),
        levels: out.levels.iter().map(|l| names(l)).collect(),
        sequence: names(&out.sequence),
        fallback: out.stats.fallback.as_ref().map(FallbackReport::from),
        rule_list,
    };
    serde_json::to_vec(&report).expect("report serialize")
}

/// A violation cube as an A-B rule: the cube is violated while one of its negative literals'
/// updates is not applied and all positive ones are, so one of the former must come before the
/// last of the latter.
fn split_clause<'a>(net: &'a Network, lits: &[Lit]) -> (Vec<&'a str>, Vec<&'a str>) {
    let pick = |positive: bool| {
        lits.iter()
            .filter(|l| l.is_positive() == positive)
            .map(|l| net.update_name(l.update()))
            .collect()
    };
    (pick(false), pick(true))
}

/// Replaces every serialized `Duration` (`{"secs": .., "nanos": ..}`) by seconds as a float, so
/// that the stats read naturally and new engine counters need no change here.
fn seconds(v: Value) -> Value {
    match v {
        Value::Object(map) => {
            if map.len() == 2 {
                if let (Some(s), Some(n)) = (
                    map.get("secs").and_then(Value::as_u64),
                    map.get("nanos").and_then(Value::as_u64),
                ) {
                    if let Ok(n) = u32::try_from(n) {
                        return Value::from(Duration::new(s, n).as_secs_f64());
                    }
                }
            }
            Value::Object(
                map.into_iter()
                    .map(|(k, v)| (k, seconds(v)))
                    .collect::<Map<_, _>>(),
            )
        }
        Value::Array(a) => Value::Array(a.into_iter().map(seconds).collect()),
        other => other,
    }
}

/// The engine error as readable text with names and the exit code it maps to.
fn failure(net: &Network, e: &Error) -> Failure {
    match e {
        Error::Unsafe { instances } => Failure {
            code: exit::UNSAFE,
            message: unsafe_message(net, instances),
        },
        Error::NoStringentOrder {
            updates,
            clauses,
            instances,
        } => {
            let mut m = String::from(
                "the stringent rules are cyclic, so the level-based synthesis finds no order \
                 (a safe order may still exist):",
            );
            for (i, &u) in updates.iter().enumerate() {
                let next = updates[(i + 1) % updates.len()];
                let (one_of, before_last_of) = split_clause(net, &clauses[i]);
                let _ = write!(
                    m,
                    "\n  {} must come before {}: rule \"one of [{}] before the last of [{}]\" \
                     for {}",
                    net.update_name(u),
                    net.update_name(next),
                    one_of.join(", "),
                    before_last_of.join(", "),
                    describe_instance(net, instances[i] as usize),
                );
            }
            Failure {
                code: exit::CYCLIC,
                message: m,
            }
        }
        Error::NoSafeOrder {
            clauses,
            instances,
            minimal,
            ..
        } => {
            let mut m = String::from(
                "no order of the updates keeps every intermediate configuration safe: ",
            );
            if *minimal {
                let _ = write!(m, "these {} rules exclude each other:", clauses.len());
            } else {
                let _ = write!(
                    m,
                    "these {} rules admit no order (a subset that was not shrunk to a minimal \
                     one):",
                    clauses.len()
                );
            }
            for (c, &i) in clauses.iter().zip(instances).take(MAX_RULES_LISTED) {
                let (one_of, before_last_of) = split_clause(net, c);
                let _ = write!(
                    m,
                    "\n  rule \"one of [{}] before the last of [{}]\" for {}",
                    one_of.join(", "),
                    before_last_of.join(", "),
                    describe_instance(net, i as usize),
                );
            }
            if clauses.len() > MAX_RULES_LISTED {
                let _ = write!(m, "\n  ... and {} more", clauses.len() - MAX_RULES_LISTED);
            }
            Failure {
                code: exit::NO_ORDER,
                message: m,
            }
        }
        Error::SearchBudget { limit, .. } => Failure::other(format!(
            "the exact search on the order rules reached its conflict budget ({limit}) without \
             a verdict (raise --max-conflicts; 0 means no limit)"
        )),
        Error::TooManyCubes { instance, limit } => Failure::other(format!(
            "the violation of {} has more than {limit} cubes (raise --max-cubes)",
            describe_instance(net, *instance)
        )),
        Error::TaskTooLarge { what, limit } => Failure::other(format!(
            "{what} exceeded the budget of {limit} BDD nodes (raise --max-nodes)"
        )),
        other => Failure::other(other.describe(net).to_string()),
    }
}

fn describe_instance(net: &Network, i: usize) -> String {
    net.properties.get(i).map_or_else(
        || format!("property instance {i}"),
        |p| net.describe_property(p),
    )
}

/// At most this many rules of a conflicting subset are listed.
const MAX_RULES_LISTED: usize = 20;

/// At most this many violated instances are listed; a broken model can violate every one of
/// its properties, and thousands of lines would bury the message.
const MAX_UNSAFE_LISTED: usize = 20;

/// One line per violated instance, naming the property and the ends that violate it.
fn unsafe_message(net: &Network, instances: &[UnsafeInstance]) -> String {
    let mut m = String::from("the end configurations are unsafe:");
    let mut i = 0;
    let mut listed = 0;
    let mut omitted = 0;
    // `instances` is sorted by (instance, corner): the corners of one instance are adjacent.
    while i < instances.len() {
        let inst = instances[i].instance;
        let mut initial = false;
        let mut target = false;
        while i < instances.len() && instances[i].instance == inst {
            match instances[i].corner {
                Corner::Initial => initial = true,
                Corner::Target => target = true,
            }
            i += 1;
        }
        if listed == MAX_UNSAFE_LISTED {
            omitted += 1;
            continue;
        }
        listed += 1;
        let ends = match (initial, target) {
            (true, true) => "in both the initial and the target configuration",
            (true, false) => "in the initial configuration",
            _ => "in the target configuration",
        };
        let _ = write!(m, "\n  {} is violated {ends}", describe_instance(net, inst));
    }
    if omitted > 0 {
        let _ = write!(m, "\n  ... and {omitted} more property instances");
    }
    m
}
