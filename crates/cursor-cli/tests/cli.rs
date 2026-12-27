//! End-to-end tests of the `cursor` binary: every test runs the real executable.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_cursor");

const BGP_SCENARIOS: [&str; 8] = [
    "fm2scrr",
    "scrr2fm",
    "fm2mcrr",
    "mcrr2fm",
    "fm2msrr",
    "acquisition",
    "split",
    "fm2mcrr-rehome",
];

/// IGP instances whose stringent rules are acyclic (one flow, the default). The seeds were
/// picked by trying seeds in order when the default was five flows, under which seed 0 gave
/// cyclic stringent rules for all four; they still have acyclic ones with one flow.
const IGP_CASES: [(&str, &str, &str); 4] = [
    ("double-igp", "abilene", "3"),
    ("halve-igp", "abilene", "3"),
    ("double-igp", "ring:8", "2"),
    ("halve-igp", "ring:8", "2"),
];

const HAND_WRITTEN: &str = r#"{
  "routers": ["R1", "R2", "R3"],
  "links": [
    {"a": "R3", "b": "R2", "weight": 4},
    {"a": "R2", "b": "R1", "weight": 4},
    {"a": "R3", "b": "R1", "weight": 9}
  ],
  "updates": [
    {"id": "a", "deltas": [{"set_weight": {"a": "R3", "b": "R2", "weight": 8}}]},
    {"id": "b", "deltas": [{"set_weight": {"a": "R2", "b": "R1", "weight": 8}}]},
    {"id": "c", "deltas": [{"set_weight": {"a": "R3", "b": "R1", "weight": 18}}]}
  ],
  "properties": [{"waypoint": {"src": "R3", "dst": "R1", "via": "R2"}}]
}"#;

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run_with(args: &[&str], stdin: Option<&[u8]>) -> Run {
    let mut child = Command::new(BIN)
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn cursor");
    if let Some(input) = stdin {
        // Written from a thread so that a large output cannot block the child while we write.
        let mut pipe = child.stdin.take().unwrap();
        let input = input.to_vec();
        std::thread::spawn(move || {
            let _ = pipe.write_all(&input);
        });
    }
    let out = child.wait_with_output().expect("wait for cursor");
    Run {
        code: out.status.code().expect("exit code"),
        stdout: String::from_utf8(out.stdout).expect("utf-8 stdout"),
        stderr: String::from_utf8(out.stderr).expect("utf-8 stderr"),
    }
}

fn run(args: &[&str]) -> Run {
    run_with(args, None)
}

/// A fresh directory per test, so that tests running in parallel do not share files.
fn scratch(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cli-{test}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn gen(dir: &Path, scenario: &str, topo: &str, seed: &str) -> PathBuf {
    gen_with(dir, scenario, topo, seed, &[])
}

/// `gen` with extra generator flags, which also go into the file name.
fn gen_with(dir: &Path, scenario: &str, topo: &str, seed: &str, extra: &[&str]) -> PathBuf {
    let file = dir.join(format!(
        "{scenario}-{}-{seed}{}.json",
        topo.replace(':', "_"),
        extra.concat()
    ));
    let mut args = vec![
        "gen",
        scenario,
        "--topology",
        topo,
        "--seed",
        seed,
        "-o",
        s(&file),
    ];
    args.extend_from_slice(extra);
    let r = run(&args);
    assert_eq!(r.code, 0, "gen {scenario} {topo}: {}", r.stderr);
    assert!(r.stdout.is_empty(), "gen -o writes nothing to stdout");
    assert!(r.stderr.contains(scenario), "summary line: {}", r.stderr);
    file
}

fn update_names(instance: &Path) -> Vec<String> {
    let spec: Value = serde_json::from_str(&std::fs::read_to_string(instance).unwrap()).unwrap();
    spec["updates"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|u| u["id"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .expect("array")
        .iter()
        .map(|x| x.as_str().expect("string").to_string())
        .collect()
}

/// A successful `synth` result: valid JSON, `sequence` a permutation of the instance's updates,
/// `levels` concatenated equal to `sequence`. Returns the parsed result.
fn check_order(stdout: &str, instance: &Path) -> Value {
    let out: Value = serde_json::from_str(stdout).expect("synth writes valid JSON");
    let names = update_names(instance);
    let seq = strings(&out["sequence"]);
    let mut sorted_seq = seq.clone();
    sorted_seq.sort();
    let mut sorted_names = names.clone();
    sorted_names.sort();
    assert_eq!(sorted_seq, sorted_names, "sequence is a permutation");
    let concat: Vec<String> = out["levels"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(strings)
        .collect();
    assert_eq!(concat, seq, "levels concatenated equal the sequence");
    assert_eq!(out["updates"].as_u64(), Some(names.len() as u64));
    assert!(out["rules"].is_u64());
    out
}

#[test]
fn igp_round_trip() {
    let dir = scratch("igp_round_trip");
    for (scenario, topo, seed) in IGP_CASES {
        let instance = gen(&dir, scenario, topo, seed);
        let r = run(&["synth", s(&instance)]);
        assert_eq!(r.code, 0, "{scenario} {topo} seed {seed}: {}", r.stderr);
        assert!(r.stdout.ends_with('\n'));
        let out = check_order(&r.stdout, &instance);
        assert!(out.get("rule_list").is_none());
        assert!(out.get("stats").is_none());
    }
}

#[test]
fn bgp_scenarios() {
    let dir = scratch("bgp_scenarios");
    for scenario in BGP_SCENARIOS {
        let instance = gen(&dir, scenario, "ring:8", "0");
        let r = run(&["synth", s(&instance)]);
        assert_eq!(r.code, 0, "{scenario}: {}", r.stderr);
        check_order(&r.stdout, &instance);
    }
}

#[test]
fn fig3_is_unsafe_at_both_ends() {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../cursor-model/tests/fixtures/fig3.json");
    let r = run(&["synth", s(&fixture)]);
    assert_eq!(r.code, 3, "{}", r.stderr);
    assert!(r.stdout.is_empty());
    assert!(
        r.stderr.contains("waypoint R3 -> R1 via R2"),
        "{}",
        r.stderr
    );
    assert!(r.stderr.contains("initial"), "{}", r.stderr);
    assert!(r.stderr.contains("target"), "{}", r.stderr);
}

#[test]
fn hand_written_instance() {
    let dir = scratch("hand_written_instance");
    let file = dir.join("h.json");
    std::fs::write(&file, HAND_WRITTEN).unwrap();

    let r = run(&["synth", s(&file)]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        r.stdout,
        "{\"updates\":3,\"rules\":2,\"levels\":[[\"c\"],[\"a\",\"b\"]],\
         \"sequence\":[\"c\",\"a\",\"b\"]}\n"
    );

    let r = run(&["synth", s(&file), "--rules"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let out = check_order(&r.stdout, &file);
    let rule = |a: &str| {
        serde_json::json!({"one_of": ["c"], "before_last_of": [a],
                           "property": "waypoint R3 -> R1 via R2"})
    };
    assert_eq!(out["rule_list"], Value::Array(vec![rule("a"), rule("b")]));
}

#[test]
fn stats_and_summary() {
    let dir = scratch("stats_and_summary");
    let file = dir.join("h.json");
    std::fs::write(&file, HAND_WRITTEN).unwrap();
    let r = run(&["synth", s(&file), "--stats", "--summary"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let out: Value = serde_json::from_str(&r.stdout).unwrap();
    let stats = out["stats"].as_object().expect("stats object");
    for key in [
        "tasks",
        "clauses",
        "levels",
        "time_slice",
        "time_run",
        "deferred_instances",
        "covered_instances",
        "relaxed_cubes",
        "rerun_tasks",
        "time_cover",
        "time_rerun",
        "time_read",
        "time_parse",
        "time_lower",
        "time_synthesize",
        "time_write",
    ] {
        assert!(stats.contains_key(key), "stats has {key}: {stats:?}");
    }
    assert!(stats["time_run"].is_f64());
    let line = r
        .stderr
        .lines()
        .find(|l| l.starts_with("summary\t"))
        .unwrap();
    let fields: Vec<&str> = line.split('\t').collect();
    assert_eq!(fields.len(), 15, "{line}");
    assert_eq!(&fields[..6], ["summary", "3", "3", "2", "2", "0"]);
    assert!(fields[6].parse::<f64>().is_ok());
    // The stringent rules are acyclic: the fallback did not run.
    assert_eq!(&fields[7..], ["-"; 8]);
    assert!(out.get("fallback").is_none());
    assert!(!stats.contains_key("fallback"), "{stats:?}");

    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../cursor-model/tests/fixtures/fig3.json");
    let r = run(&["synth", s(&fixture), "--summary"]);
    let line = r
        .stderr
        .lines()
        .find(|l| l.starts_with("summary\t"))
        .unwrap();
    let fields: Vec<&str> = line.split('\t').collect();
    assert_eq!(fields.len(), 15, "{line}");
    assert_eq!(&fields[..6], ["summary", "3", "2", "-", "-", "3"]);
    assert_eq!(&fields[7..], ["-"; 8]);
}

/// Everything before `stats` (which is always last).
fn without_stats(stdout: &str) -> &str {
    &stdout[..stdout.find(",\"stats\":").expect("stats present")]
}

#[test]
fn output_independent_of_threads() {
    let dir = scratch("output_independent_of_threads");
    let mut instances = vec![gen(&dir, "double-igp", "abilene", "3")];
    // Eight IGP tasks, so that four workers really interleave; seed 20 is acyclic.
    let big = dir.join("big.json");
    let r = run(&[
        "gen",
        "double-igp",
        "--topology",
        "ba:30:2",
        "--flows",
        "8",
        "--seed",
        "20",
        "-o",
        s(&big),
    ]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    instances.push(big);
    // A cyclic instance (five flows; the default of one flow gives an acyclic one here). With
    // `--no-fallback` it fails with exit code 4, and the failure message must not depend on
    // the thread count either; by default the decomposition of the fallback finds the order.
    let cyclic = gen_with(&dir, "double-igp", "abilene", "0", &["--flows", "5"]);
    let r = run(&["synth", s(&cyclic), "--no-fallback"]);
    assert_eq!(r.code, 4, "abilene seed 0 with five flows is cyclic");
    assert!(r.stdout.is_empty());
    assert!(
        r.stderr.contains("the stringent rules are cyclic"),
        "{}",
        r.stderr
    );
    let one = run(&["synth", s(&cyclic), "--no-fallback", "--threads", "1"]);
    let four = run(&["synth", s(&cyclic), "--no-fallback", "--threads", "4"]);
    assert_eq!((one.code, &one.stderr), (four.code, &four.stderr));
    let r = run(&["synth", s(&cyclic)]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let out = check_order(&r.stdout, &cyclic);
    assert_eq!(out["fallback"]["components"].as_u64(), Some(0));
    assert_eq!(out["fallback"]["rule_updates"].as_u64(), Some(14));
    instances.push(cyclic);
    // No safe order (exit code 5).
    instances.push(gen_with(
        &dir,
        "double-igp",
        "abilene",
        "4",
        &["--flows", "50"],
    ));
    for instance in &instances {
        let one = run(&["synth", s(instance), "--rules", "--threads", "1"]);
        let four = run(&["synth", s(instance), "--rules", "--threads", "4"]);
        assert_eq!(one.code, four.code);
        assert_eq!(one.stdout, four.stdout);
        assert_eq!(one.stderr, four.stderr);

        let plain = one.stdout;
        let one = run(&["synth", s(instance), "--rules", "--stats", "--threads", "1"]);
        let four = run(&["synth", s(instance), "--rules", "--stats", "--threads", "4"]);
        assert_eq!(one.code, four.code);
        if one.code == 0 {
            assert_eq!(without_stats(&one.stdout), without_stats(&four.stdout));
            // Adding `stats` leaves the bytes before it unchanged.
            assert_eq!(format!("{}}}\n", without_stats(&one.stdout)), plain);
        }
    }
}

#[test]
fn stdin_output_file_and_pretty() {
    let dir = scratch("stdin_output_file_and_pretty");
    let instance = gen(&dir, "double-igp", "abilene", "3");
    let text = std::fs::read(&instance).unwrap();

    // gen to stdout is the same instance as gen -o.
    let r = run(&["gen", "double-igp", "--topology", "abilene", "--seed", "3"]);
    assert_eq!(r.code, 0);
    assert_eq!(r.stdout.as_bytes(), &text[..]);

    // --pretty: indented, same content.
    let pretty = run(&[
        "gen",
        "double-igp",
        "--topology",
        "abilene",
        "--seed",
        "3",
        "--pretty",
    ]);
    assert_eq!(pretty.code, 0);
    assert!(pretty.stdout.lines().count() > 10);
    assert_eq!(
        serde_json::from_str::<Value>(&pretty.stdout).unwrap(),
        serde_json::from_slice::<Value>(&text).unwrap()
    );

    let from_file = run(&["synth", s(&instance), "--rules"]);
    assert_eq!(from_file.code, 0, "{}", from_file.stderr);
    let from_stdin = run_with(&["synth", "-", "--rules"], Some(&text));
    assert_eq!(from_stdin.code, 0, "{}", from_stdin.stderr);
    assert_eq!(from_file.stdout, from_stdin.stdout);

    let out = dir.join("out.json");
    let to_file = run(&["synth", s(&instance), "--rules", "-o", s(&out)]);
    assert_eq!(to_file.code, 0, "{}", to_file.stderr);
    assert!(to_file.stdout.is_empty());
    assert_eq!(std::fs::read_to_string(&out).unwrap(), from_file.stdout);
}

#[test]
fn failed_synthesis_creates_no_output_file() {
    let dir = scratch("failed_synthesis_creates_no_output_file");
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../cursor-model/tests/fixtures/fig3.json");
    let out = dir.join("out.json");
    let r = run(&["synth", s(&fixture), "-o", s(&out)]);
    assert_eq!(r.code, 3);
    assert!(!out.exists());
}

fn assert_failure(r: &Run, needles: &[&str]) {
    assert_eq!(r.code, 1, "{}", r.stderr);
    assert!(r.stdout.is_empty());
    for n in needles {
        assert!(r.stderr.contains(n), "stderr names {n:?}: {}", r.stderr);
    }
}

#[test]
fn gen_errors() {
    assert_failure(
        &run(&["gen", "triple-igp", "--topology", "abilene"]),
        &["unknown scenario", "triple-igp", "double-igp"],
    );
    assert_failure(
        &run(&["gen", "double-igp", "--topology", "torus:3"]),
        &["topology", "torus:3"],
    );
    assert_failure(
        &run(&["gen", "double-igp", "--topology", "ring:2"]),
        &["ring:2"],
    );
    assert_failure(
        &run(&[
            "gen",
            "double-igp",
            "--topology",
            "abilene",
            "--clusters",
            "2",
        ]),
        &["clusters"],
    );
}

#[test]
fn synth_input_errors() {
    let dir = scratch("synth_input_errors");
    let missing = dir.join("does-not-exist.json");
    assert_failure(
        &run(&["synth", s(&missing)]),
        &["cannot read", "does-not-exist.json"],
    );

    let bad_json = dir.join("bad.json");
    std::fs::write(&bad_json, "{\"routers\": [\"R1\",").unwrap();
    assert_failure(
        &run(&["synth", s(&bad_json)]),
        &["bad.json", "not a valid instance"],
    );
    assert_failure(
        &run_with(&["synth", "-"], Some(b"not json")),
        &["standard input", "not a valid instance"],
    );

    let dup = dir.join("dup.json");
    std::fs::write(
        &dup,
        r#"{"routers": ["R1", "R2", "R1"], "links": [{"a": "R1", "b": "R2", "weight": 1}]}"#,
    )
    .unwrap();
    assert_failure(
        &run(&["synth", s(&dup)]),
        &["dup.json", "not a valid model", "duplicate router", "R1"],
    );

    let unwritable = dir.join("no-such-dir").join("out.json");
    let fig3 =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../cursor-model/tests/fixtures/fig3.json");
    let h = dir.join("h.json");
    std::fs::write(&h, HAND_WRITTEN).unwrap();
    assert_failure(
        &run(&["synth", s(&h), "-o", s(&unwritable)]),
        &["cannot write", "out.json"],
    );
    // Exit code 3 wins over output problems: nothing is written for an unsafe instance.
    assert_eq!(run(&["synth", s(&fig3), "-o", s(&unwritable)]).code, 3);
}

#[test]
fn budgets_name_their_option() {
    let dir = scratch("budgets_name_their_option");
    let file = dir.join("h.json");
    std::fs::write(&file, HAND_WRITTEN).unwrap();
    // The hand-written instance needs more than one BDD node and has two cubes.
    assert_failure(
        &run(&["synth", s(&file), "--max-nodes", "1"]),
        &["BDD nodes", "--max-nodes"],
    );
    assert_failure(
        &run(&["synth", s(&file), "--max-cubes", "1"]),
        &["cubes", "--max-cubes"],
    );
    // A budget large enough changes nothing.
    let r = run(&["synth", s(&file), "--max-nodes", "1000000"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout, run(&["synth", s(&file)]).stdout);
}

#[test]
fn usage_errors_exit_2() {
    assert_eq!(run(&["synth"]).code, 2);
    assert_eq!(run(&["synth", "x.json", "--threads", "many"]).code, 2);
    assert_eq!(run(&["gen", "double-igp"]).code, 2);
    assert_eq!(run(&["frobnicate"]).code, 2);
}

#[test]
fn help_lists_scenarios_topologies_and_exit_codes() {
    let r = run(&["gen", "--help"]);
    assert_eq!(r.code, 0);
    for name in BGP_SCENARIOS
        .iter()
        .chain(&["double-igp", "halve-igp", "clos-refresh"])
    {
        assert!(
            r.stdout.contains(&format!("\n  {name} ")),
            "gen help lists {name}"
        );
    }
    assert!(
        r.stdout.contains("--waypoints-only"),
        "gen help lists --waypoints-only"
    );
    for topo in [
        "abilene",
        "ring:<n>",
        "grid:<w>x<h>",
        "ba:<n>:<m>",
        "gml:<path>",
        "clos:<pods>",
    ] {
        assert!(r.stdout.contains(topo), "gen help lists {topo}");
    }
    let r = run(&["synth", "--help"]);
    assert_eq!(r.code, 0);
    for option in [
        "--max-cubes <N>",
        "--max-nodes <N>",
        "--no-skip-covered",
        "--egress-waypoints",
        "--no-fallback",
        "--max-conflicts <N>",
        "--fallback-search <SEARCH>",
        "--max-dead-ends <N>",
        "--smt2 <FILE>",
    ] {
        assert!(r.stdout.contains(option), "synth help lists {option}");
    }
    for code in ["  0  ", "  1  ", "  2  ", "  3  ", "  4  ", "  5  "] {
        assert!(
            r.stdout.contains(code),
            "synth help explains exit code {code}"
        );
    }
}

fn example(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../examples/{name}"))
}

/// The instances in `examples/` give what they are documented to give.
#[test]
fn examples() {
    let r = run(&["synth", s(&example("fig1.json"))]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let out = check_order(&r.stdout, &example("fig1.json"));
    assert_eq!(out["rules"].as_u64(), Some(3));
    assert_eq!(
        out["levels"],
        serde_json::json!([
            ["rr-R1-R3", "rr-R2-R4"],
            ["rm-R1-R4", "rm-R2-R3", "rm-R3-R4"]
        ])
    );

    let r = run(&["synth", s(&example("triangle.json"))]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let out = check_order(&r.stdout, &example("triangle.json"));
    assert_eq!(out["levels"], serde_json::json!([["c"], ["a", "b"]]));

    let r = run(&["synth", s(&example("fig3.json"))]);
    assert_eq!(r.code, 3, "{}", r.stderr);
    assert!(r.stdout.is_empty());
    assert!(
        r.stderr.contains(
            "waypoint R3 -> R1 via R2 is violated in both the initial and the target configuration"
        ),
        "{}",
        r.stderr
    );
}

/// `examples/ebgp.json` (two leaves whose uplinks move from an old spine to a new one of the same
/// AS) gives its documented rules, and instances next to it that have no meaning are refused.
#[test]
fn ebgp_example() {
    let text = std::fs::read_to_string(example("ebgp.json")).unwrap();
    let synth = |text: &str| run_with(&["synth", "-", "--rules"], Some(text.as_bytes()));
    let r = synth(&text);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let out: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(
        out["levels"],
        serde_json::json!([["add1", "add2"], ["rm1", "rm2"]])
    );
    let rule = |a: &str, b: &str| {
        serde_json::json!({"one_of": [a], "before_last_of": [b],
                           "property": "reachability leaf1 -> prefix rack2"})
    };
    let rules = [
        rule("add1", "rm1"),
        rule("add2", "rm1"),
        rule("add1", "rm2"),
        rule("add2", "rm2"),
    ];
    let have = out["rule_list"].as_array().unwrap();
    assert_eq!(have.len(), rules.len(), "{have:?}");
    assert!(rules.iter().all(|r| have.contains(r)), "{have:?}");

    // What the model has no meaning for is refused with the names.
    let bad = |from: &str, to: &str, needles: &[&str]| {
        assert_eq!(text.matches(from).count(), 1, "{from}");
        assert_failure(&synth(&text.replace(from, to)), needles);
    };
    bad("65002", "65000", &["leaf2", "old", "65000"]);
    bad("65001", "65535", &["leaf1", "65535"]);
    bad(
        r#""external""#,
        r#""ibgp": [{"a": "old", "b": "new", "kind": "peer"}], "external""#,
        &["unsupported", "iBGP", "old", "new"],
    );
    bad(
        r#""prefix": "rack2"}],"#,
        r#""prefix": "rack2", "local_pref": 200}],"#,
        &["unsupported", "local_pref", "rack2", "leaf2"],
    );
}

/// `gen --waypoints-only` keeps only the waypoint properties of `primary`; `synth
/// --egress-waypoints` reads all of them by egress, with no IGP run, and finds an order.
#[test]
fn waypoints_only_and_egress_waypoints() {
    let dir = scratch("waypoints_only_and_egress_waypoints");
    let flags = ["--primary-prefix", "--waypoints-only"];
    let instance = gen_with(&dir, "fm2msrr", "ba:30:2", "0", &flags);
    let spec: Value = serde_json::from_str(&std::fs::read_to_string(&instance).unwrap()).unwrap();
    let props = spec["properties"].as_array().unwrap();
    assert!(!props.is_empty());
    assert!(props.iter().all(|p| p["waypoint"]["prefix"] == "primary"));
    let full = gen_with(&dir, "fm2msrr", "ba:30:2", "0", &["--primary-prefix"]);
    assert_eq!(update_names(&full), update_names(&instance));

    let r = run(&["synth", s(&instance), "--egress-waypoints", "--stats"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let out = check_order(&r.stdout, &instance);
    let stats = &out["stats"];
    assert_eq!(
        stats["egress_waypoint_instances"].as_u64(),
        Some(props.len() as u64)
    );
    assert_eq!(stats["deferred_instances"].as_u64(), Some(0));
    assert_eq!(stats["bgp_igp_runs"].as_u64(), Some(0));
    // Off by default: nothing is read by egress (this instance also succeeds that way).
    let r = run(&["synth", s(&instance), "--stats"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let out = check_order(&r.stdout, &instance);
    assert_eq!(out["stats"]["egress_waypoint_instances"].as_u64(), Some(0));

    // Without --primary-prefix there are no waypoint properties to keep.
    assert_failure(
        &run(&[
            "gen",
            "fm2msrr",
            "--topology",
            "ba:30:2",
            "--waypoints-only",
        ]),
        &["waypoints_only", "--primary-prefix"],
    );
}

/// The fields of the `--summary` line on standard error.
fn summary_fields(stderr: &str) -> Vec<String> {
    let line = stderr
        .lines()
        .find(|l| l.starts_with("summary\t"))
        .expect("summary line");
    let fields: Vec<String> = line.split('\t').map(str::to_string).collect();
    assert_eq!(fields.len(), 15, "{line}");
    fields
}

/// `double-igp` on Abilene with 20 flows, seed 1: cyclic stringent rules, two components left
/// by the decomposition, both settled by the greedy order (no dead end for the learn search, the
/// default).
#[test]
fn fallback_finds_an_order() {
    let dir = scratch("fallback_finds_an_order");
    let instance = gen_with(&dir, "double-igp", "abilene", "1", &["--flows", "20"]);
    let r = run(&["synth", s(&instance), "--summary"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let out = check_order(&r.stdout, &instance);
    assert_eq!(out["rules"].as_u64(), Some(26));
    assert_eq!(
        out["fallback"],
        serde_json::json!({"rule_updates": 13, "components": 2, "component_updates": 11,
                           "component_rules": 23, "greedy_components": 2,
                           "solver_components": 0, "solver_updates": 0, "solver_rules": 0,
                           "solver_rounds": 0, "conflicts": 0,
                           "learn": {"graphs": 3, "decomposed": 1, "candidates": 1,
                                     "learn_components": 0, "dead_ends": 0, "learnt_rules": 0,
                                     "learnt_a_updates": 0, "learnt_b_updates": 0,
                                     "proof_rules": 0, "handoffs": 0, "learn_rounds": 0,
                                     "activated_rules": 0, "mirrored": 0}})
    );
    // The key sits between `sequence` and `rule_list`.
    let with_rules = run(&["synth", s(&instance), "--rules"]);
    let (seq, fb, rl) = (
        with_rules.stdout.find("\"sequence\"").unwrap(),
        with_rules.stdout.find("\"fallback\"").unwrap(),
        with_rules.stdout.find("\"rule_list\"").unwrap(),
    );
    assert!(seq < fb && fb < rl, "{}", with_rules.stdout);
    let f = summary_fields(&r.stderr);
    assert_eq!(&f[1..6], ["11", "14", "26", "7", "0"]);
    assert_eq!(&f[7..14], ["greedy", "13", "11", "23", "0", "0", "0"]);
    assert!(f[14].parse::<f64>().is_ok(), "{f:?}");

    let one = run(&["synth", s(&instance), "--threads", "1"]);
    let four = run(&["synth", s(&instance), "--threads", "4"]);
    assert_eq!(one.stdout, four.stdout);
    assert_eq!(one.stdout, r.stdout);

    let r = run(&["synth", s(&instance), "--stats"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let out: Value = serde_json::from_str(&r.stdout).unwrap();
    let f = out["stats"]["fallback"]
        .as_object()
        .expect("stats.fallback");
    assert!(f["time"].is_f64(), "{f:?}");
    for key in [
        "passes",
        "largest_rules",
        "decisions",
        "restarts",
        "deleted_clauses",
    ] {
        assert!(f[key].is_u64(), "stats.fallback has {key}: {f:?}");
    }
    assert_eq!(f["greedy_components"].as_u64(), Some(2));
    // The dependency graphs explored: the stringent graph, the decomposed one (it settled 3 of
    // the 26 rules) and the greedy order as the one candidate. The learn search's counters under
    // the learn search, the default, and not under --fallback-search solver.
    let graphs = ["graphs", "decomposed", "candidates"].map(|k| f[k].as_u64());
    assert_eq!(graphs, [Some(3), Some(1), Some(1)], "{f:?}");
    assert_eq!(f["learn"]["dead_ends"].as_u64(), Some(0), "{f:?}");
    let solver = run(&[
        "synth",
        s(&instance),
        "--stats",
        "--fallback-search",
        "solver",
    ]);
    let solver: Value = serde_json::from_str(&solver.stdout).unwrap();
    let g = solver["stats"]["fallback"]
        .as_object()
        .expect("stats.fallback");
    assert!(!g.contains_key("learn"), "{g:?}");
    assert_eq!(
        &r.stdout[..without_stats(&r.stdout).len()],
        &one.stdout[..one.stdout.len() - 2]
    );

    // No limit is accepted and changes nothing here.
    let r = run(&["synth", s(&instance), "--max-conflicts", "0"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout, one.stdout);
}

/// The fields of the `search` line on standard error (with --summary and --fallback-search).
fn search_fields(stderr: &str) -> Vec<String> {
    let line = stderr
        .lines()
        .find(|l| l.starts_with("search\t"))
        .expect("search line");
    let fields: Vec<String> = line.split('\t').map(str::to_string).collect();
    assert_eq!(fields.len(), 15, "{line}");
    fields
}

/// The two searches of the fallback: the learn search, the default (also as `--fallback-search
/// learn`), and `--fallback-search solver`. Acyclic stringent rules give the same output under
/// both; so does an input that the greedy order settles, but for the `learn` object in
/// `fallback`. On `halve-igp` on Abilene with 50 flows, seed 2, where the solver search runs the
/// solver, one dead end with one learnt rule and one round (a full order that breaks 4 rules not
/// active yet) give the order (5 graphs); with one dead end allowed, the solver takes over. On
/// `double-igp` with 50 flows, seed 0, two dead ends, one learnt rule and three rounds end in the
/// proof that no order exists, with 6 rules where the solver search names 10.
#[test]
fn fallback_search_learn() {
    let dir = scratch("fallback_search_learn");
    let learn = ["--summary", "--fallback-search", "learn"];
    let synth = |instance: &Path, extra: &[&str]| {
        let mut args = vec!["synth", s(instance)];
        args.extend_from_slice(extra);
        run(&args)
    };

    let file = dir.join("h.json");
    std::fs::write(&file, HAND_WRITTEN).unwrap();
    let default = synth(&file, &["--summary"]);
    let r = synth(&file, &learn);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout, default.stdout);
    assert!(!default.stderr.contains("search\t"), "{}", default.stderr);
    let solver = synth(&file, &["--fallback-search", "solver"]);
    assert_eq!(solver.stdout, default.stdout);
    assert_eq!(
        &search_fields(&r.stderr)[1..],
        ["learn", "-", "-", "-", "-", "-", "-", "-", "-", "-", "-", "-", "-", "-"]
    );

    let instance = gen_with(&dir, "double-igp", "abilene", "1", &["--flows", "20"]);
    let default = synth(&instance, &[]);
    let solver = synth(&instance, &["--fallback-search", "solver"]);
    let r = synth(&instance, &learn);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout, default.stdout);
    let mut out = check_order(&r.stdout, &instance);
    assert_eq!(
        out["fallback"]["learn"],
        serde_json::json!({"graphs": 3, "decomposed": 1, "candidates": 1, "learn_components": 0,
                           "dead_ends": 0, "learnt_rules": 0, "learnt_a_updates": 0,
                           "learnt_b_updates": 0, "proof_rules": 0, "handoffs": 0,
                           "learn_rounds": 0, "activated_rules": 0, "mirrored": 0})
    );
    out["fallback"].as_object_mut().unwrap().remove("learn");
    assert_eq!(out, serde_json::from_str::<Value>(&solver.stdout).unwrap());
    assert_eq!(summary_fields(&r.stderr)[7], "greedy");
    assert_eq!(
        &search_fields(&r.stderr)[1..],
        ["learn", "3", "1", "1", "0", "0", "0", "0", "0", "0", "0", "0", "0", "0"]
    );
    let r = synth(&instance, &["--summary", "--fallback-search", "solver"]);
    assert_eq!(r.stdout, solver.stdout);
    assert_eq!(
        &search_fields(&r.stderr)[1..],
        ["solver", "3", "1", "1", "0", "-", "-", "-", "-", "-", "-", "-", "-", "-"]
    );

    let instance = gen_with(&dir, "halve-igp", "abilene", "2", &["--flows", "50"]);
    let r = synth(&instance, &["--summary", "--fallback-search", "solver"]);
    assert_eq!(summary_fields(&r.stderr)[7], "solver");
    let default = synth(&instance, &["--summary"]);
    assert_eq!(summary_fields(&default.stderr)[7], "learn");
    let r = synth(&instance, &learn);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(r.stdout, default.stdout);
    let out = check_order(&r.stdout, &instance);
    assert_eq!(out["fallback"]["solver_components"].as_u64(), Some(0));
    assert_eq!(
        out["fallback"]["learn"]["learn_components"].as_u64(),
        Some(1)
    );
    assert_eq!(summary_fields(&r.stderr)[7], "learn");
    assert_eq!(
        &search_fields(&r.stderr)[1..],
        ["learn", "5", "1", "3", "0", "1", "1", "3", "2", "0", "0", "1", "4", "0"]
    );
    let r = synth(
        &instance,
        &[
            "--summary",
            "--fallback-search",
            "learn",
            "--max-dead-ends",
            "1",
        ],
    );
    assert_eq!(r.code, 0, "{}", r.stderr);
    check_order(&r.stdout, &instance);
    assert_eq!(summary_fields(&r.stderr)[7], "solver");
    let f = search_fields(&r.stderr);
    assert_eq!(
        (f[6].as_str(), f[7].as_str(), f[11].as_str()),
        ("1", "0", "1"),
        "{f:?}"
    );

    let instance = gen_with(&dir, "double-igp", "abilene", "0", &["--flows", "50"]);
    let r = synth(&instance, &learn);
    assert_eq!(r.code, 5, "{}", r.stderr);
    assert!(
        r.stderr.contains("these 6 rules exclude each other"),
        "{}",
        r.stderr
    );
    assert_eq!(summary_fields(&r.stderr)[7], "none");
    assert_eq!(
        &search_fields(&r.stderr)[1..],
        ["learn", "7", "1", "5", "0", "2", "1", "3", "1", "6", "0", "3", "14", "0"]
    );
    let r = synth(&instance, &[]);
    assert_eq!(r.code, 5, "{}", r.stderr);
    assert!(
        r.stderr.contains("these 6 rules exclude each other"),
        "{}",
        r.stderr
    );
    let r = synth(&instance, &["--fallback-search", "solver"]);
    assert_eq!(r.code, 5, "{}", r.stderr);
    assert!(
        r.stderr.contains("these 10 rules exclude each other"),
        "{}",
        r.stderr
    );
}

/// `double-igp` on Abilene with 50 flows, seed 4: two rules that need each other's update first.
#[test]
fn no_safe_order_exits_5() {
    let dir = scratch("no_safe_order_exits_5");
    let instance = gen_with(&dir, "double-igp", "abilene", "4", &["--flows", "50"]);
    let out = dir.join("out.json");
    let r = run(&["synth", s(&instance), "--summary", "-o", s(&out)]);
    assert_eq!(r.code, 5, "{}", r.stderr);
    assert!(r.stdout.is_empty());
    assert!(!out.exists());
    for needle in [
        "no order of the updates keeps every intermediate configuration safe",
        "these 2 rules exclude each other",
        "rule \"one of [w-Indianapolis-Atlanta] before the last of [w-KansasCity-Houston]\"",
        "rule \"one of [w-KansasCity-Houston] before the last of [w-Indianapolis-Atlanta]\"",
    ] {
        assert!(
            r.stderr.contains(needle),
            "stderr names {needle:?}: {}",
            r.stderr
        );
    }
    let f = summary_fields(&r.stderr);
    assert_eq!(&f[1..6], ["11", "14", "152", "-", "5"]);
    assert_eq!(&f[7..11], ["none", "14", "14", "152"]);
    assert!(f[14].parse::<f64>().is_ok(), "{f:?}");
    // Exit code 4 only without the fallback; the rules are known either way.
    let r = run(&["synth", s(&instance), "--summary", "--no-fallback"]);
    assert_eq!(r.code, 4, "{}", r.stderr);
    let f = summary_fields(&r.stderr);
    assert_eq!(&f[1..6], ["11", "14", "152", "-", "4"]);
    assert_eq!(&f[7..], ["-"; 8]);
}

/// `clos-refresh` on an 8-pod fabric: cyclic stringent rules that only a search settles (the
/// learn search by default, the solver under `--fallback-search solver`); one more required path
/// leaves no safe order. The Clos flags belong to `clos-refresh` alone.
#[test]
fn clos_refresh() {
    let dir = scratch("clos_refresh");
    let instance = gen(&dir, "clos-refresh", "clos:8", "0");
    let r = run(&["synth", s(&instance), "--summary"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let out = check_order(&r.stdout, &instance);
    assert_eq!(out["updates"].as_u64(), Some(32));
    let f = summary_fields(&r.stderr);
    assert_eq!(&f[1..6], ["84", "32", "952", "16", "0"]);
    assert_eq!(f[7], "learn");
    // eBGP on all 256 cables, no IGP and no iBGP.
    let spec: Value = serde_json::from_str(&std::fs::read_to_string(&instance).unwrap()).unwrap();
    assert_eq!(spec["links"], serde_json::json!([]));
    assert_eq!(spec["ibgp"], Value::Null);
    assert_eq!(spec["ebgp"].as_array().unwrap().len(), 256);
    assert_eq!(spec["asns"].as_array().unwrap().len(), 84);
    let r = run(&[
        "synth",
        s(&instance),
        "--summary",
        "--fallback-search",
        "solver",
    ]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    check_order(&r.stdout, &instance);
    assert_eq!(summary_fields(&r.stderr)[7], "solver");
    let r = run(&["synth", s(&instance), "--no-fallback"]);
    assert_eq!(r.code, 4, "{}", r.stderr);

    let tight = gen_with(&dir, "clos-refresh", "clos:8", "0", &["--min-paths", "15"]);
    let r = run(&["synth", s(&tight)]);
    assert_eq!(r.code, 5, "{}", r.stderr);
    assert!(
        r.stderr
            .contains("multipath t0.0 -> prefix rack1.0 with at least 15 paths"),
        "{}",
        r.stderr
    );

    assert_failure(
        &run(&[
            "gen",
            "fm2scrr",
            "--topology",
            "abilene",
            "--fabric-every",
            "2",
        ]),
        &["--fabric-every", "clos-refresh"],
    );
    assert_failure(
        &run(&[
            "gen",
            "clos-refresh",
            "--topology",
            "clos:8",
            "--clusters",
            "2",
        ]),
        &["--clusters", "clos-refresh"],
    );
    assert_failure(
        &run(&["gen", "clos-refresh", "--topology", "abilene"]),
        &["abilene", "clos:<pods>"],
    );
    assert_failure(
        &run(&[
            "gen",
            "clos-refresh",
            "--topology",
            "clos:8",
            "--spine-swaps",
            "4",
        ]),
        &["spine_swaps"],
    );
}

/// The conflict budget of the solver search, on `double-igp` on Abilene with 50 flows, seed 0
/// (no safe order; the solver search needs 6 conflicts). The learn search, the default, settles
/// it without the solver, so the budget does not stop it.
#[test]
fn conflict_budget_names_its_option() {
    let dir = scratch("conflict_budget_names_its_option");
    let instance = gen_with(&dir, "double-igp", "abilene", "0", &["--flows", "50"]);
    let solver = |extra: &[&str]| {
        let mut args = vec!["synth", s(&instance), "--fallback-search", "solver"];
        args.extend_from_slice(extra);
        run(&args)
    };
    let r = solver(&["--max-conflicts", "1", "--summary"]);
    assert_failure(&r, &["conflict budget (1)", "--max-conflicts"]);
    let f = summary_fields(&r.stderr);
    assert_eq!(&f[3..6], ["65", "-", "1"]);
    assert_eq!(&f[7..9], ["budget", "14"]);
    assert_eq!(f[13], "1");
    // Enough for the proof but not for shrinking the subset: not minimal.
    let r = solver(&["--max-conflicts", "6"]);
    assert_eq!(r.code, 5, "{}", r.stderr);
    assert!(
        r.stderr
            .contains("a subset that was not shrunk to a minimal one"),
        "{}",
        r.stderr
    );
    let r = solver(&[]);
    assert_eq!(r.code, 5, "{}", r.stderr);
    assert!(
        r.stderr.contains("rules exclude each other"),
        "{}",
        r.stderr
    );
    let r = run(&["synth", s(&instance), "--max-conflicts", "1"]);
    assert_eq!(r.code, 5, "{}", r.stderr);
    assert!(
        r.stderr.contains("these 6 rules exclude each other"),
        "{}",
        r.stderr
    );
}

/// Checks an SMT-LIB file written by `--smt2` for an instance with `rules` rules.
fn check_smt2(path: &Path, rules: usize) {
    let text = std::fs::read_to_string(path).expect("smt2 file written");
    let first = text.lines().next().unwrap();
    assert!(first.starts_with("; A-B rules"), "{first}");
    assert!(text.contains(&format!("; rules: {rules}\n")), "{text}");
    assert!(text.contains("\n(set-logic QF_IDL)\n"));
    assert!(
        text.contains("(declare-const x0 Int) ; w-"),
        "update names in comments"
    );
    assert_eq!(
        text.lines().filter(|l| l.starts_with("(assert ")).count(),
        rules
    );
    assert!(text.ends_with("\n(check-sat)\n"));
}

#[test]
fn smt2_file() {
    let dir = scratch("smt2_file");
    let ok = gen_with(&dir, "double-igp", "abilene", "1", &["--flows", "20"]);
    let path = dir.join("ok.smt2");
    let r = run(&["synth", s(&ok), "--smt2", s(&path)]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    check_smt2(&path, 26);
    // The result is the same with and without the file.
    assert_eq!(r.stdout, run(&["synth", s(&ok)]).stdout);

    // Written also when no safe order follows.
    let none = gen_with(&dir, "double-igp", "abilene", "4", &["--flows", "50"]);
    let path = dir.join("none.smt2");
    let r = run(&["synth", s(&none), "--smt2", s(&path)]);
    assert_eq!(r.code, 5, "{}", r.stderr);
    check_smt2(&path, 152);

    // Not written for an unsafe end configuration.
    let path = dir.join("fig3.smt2");
    let r = run(&["synth", s(&example("fig3.json")), "--smt2", s(&path)]);
    assert_eq!(r.code, 3, "{}", r.stderr);
    assert!(!path.exists());

    let unwritable = dir.join("no-such-dir").join("rules.smt2");
    assert_failure(
        &run(&["synth", s(&ok), "--smt2", s(&unwritable)]),
        &["cannot write", "rules.smt2"],
    );
}
