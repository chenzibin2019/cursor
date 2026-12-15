//! `cursor synth`: reads an instance, runs the pipeline, writes the order as JSON
//! (design.md, sections 10 and 12).

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::Args;
use cursor_core::pipeline::{synthesize, Corner, Error, Options, Output, UnsafeInstance};
use cursor_core::rules::Lit;
use cursor_model::{Network, Spec};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::{exit, io, Failure};

const AFTER_HELP: &str = "\
Output (one JSON object, compact):
  updates     number of updates
  rules       number of normalized order rules
  levels      the updates grouped into levels; apply level 0 first, any order inside a level
  sequence    the levels concatenated: one safe order
  rule_list   with --rules: each rule says one of `one_of` must be applied before the last
              of `before_last_of`, with the property instance behind it
  stats       with --stats: engine counters and phase times, and the times of the CLI's own
              phases (read, parse, lower, synthesize, write), all times in seconds
Everything except `stats` is identical for any --threads.

Exit codes:
  0  success
  1  any other failure: unreadable input, invalid JSON, invalid model, unsupported input,
     cube or BDD node budget exceeded (--max-cubes, --max-nodes), unwritable output
  2  usage error (malformed command line)
  3  the initial or the target configuration violates a property
  4  the stringent rules are cyclic, so the level-based synthesis finds no order (a safe
     order may still exist; the heuristic cannot tell)";

/// Synthesize a safe update order for an instance (a JSON network model, as written by `cursor
/// gen`).
#[derive(Args, Debug)]
#[command(after_help = AFTER_HELP)]
pub struct SynthArgs {
    /// The instance file, or `-` for standard input.
    #[arg(value_name = "FILE | -")]
    pub input: PathBuf,
    /// Worker threads; 0 means one per core.
    #[arg(long, value_name = "N", default_value_t = Options::default().threads)]
    pub threads: usize,
    /// One next hop per router (the lowest link) instead of equal-cost multi-path forwarding.
    #[arg(long)]
    pub no_ecmp: bool,
    /// Largest number of cubes the violation of one property instance may have.
    #[arg(long, value_name = "N", default_value_t = Options::default().max_cubes_per_property)]
    pub max_cubes: usize,
    /// Largest number of BDD nodes one task may hold (a task: the properties towards one IGP
    /// destination, or the BGP prefixes announced by the same egress routers).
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
    #[arg(long)]
    pub egress_waypoints: bool,
    /// Add a `stats` object with counters and phase times.
    #[arg(long)]
    pub stats: bool,
    /// Add `rule_list`, the normalized order rules with the property behind each.
    #[arg(long)]
    pub rules: bool,
    /// Also print one tab-separated line to standard error: `summary`, routers, updates,
    /// rules, levels, exit code, synthesis wall time in seconds (`-` where unknown).
    #[arg(long)]
    pub summary: bool,
    /// Write the result to FILE instead of standard output.
    #[arg(short = 'o', long = "output", value_name = "FILE")]
    pub output: Option<PathBuf>,
}

/// What `--summary` reports; filled in as far as the run got.
#[derive(Default)]
struct Summary {
    routers: Option<usize>,
    updates: Option<usize>,
    rules: Option<usize>,
    levels: Option<usize>,
    synthesize: Option<Duration>,
}

/// Runs `cursor synth`.
pub fn run(args: &SynthArgs) -> Result<(), Failure> {
    let mut summary = Summary::default();
    let result = run_inner(args, &mut summary);
    if args.summary {
        let opt = |v: Option<usize>| v.map_or_else(|| "-".to_string(), |v| v.to_string());
        let code = result.as_ref().map_or_else(|f| f.code, |_| exit::OK);
        eprintln!(
            "summary\t{}\t{}\t{}\t{}\t{}\t{}",
            opt(summary.routers),
            opt(summary.updates),
            opt(summary.rules),
            opt(summary.levels),
            code,
            summary
                .synthesize
                .map_or_else(|| "-".to_string(), |d| format!("{:.6}", d.as_secs_f64())),
        );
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
    };
    let t = Instant::now();
    let result = synthesize(&net, &opts);
    let time_synthesize = t.elapsed();
    summary.synthesize = Some(time_synthesize);
    let out = result.map_err(|e| failure(&net, &e))?;
    summary.rules = Some(out.clauses.len());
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

#[derive(Serialize)]
struct Report<'a> {
    updates: usize,
    rules: usize,
    levels: Vec<Vec<&'a str>>,
    sequence: Vec<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rule_list: Option<Vec<Rule<'a>>>,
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
