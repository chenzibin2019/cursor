//! End-to-end tests of the `cursor` binary: every test runs the real executable.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_cursor");

const BGP_SCENARIOS: [&str; 7] = [
    "fm2scrr",
    "scrr2fm",
    "fm2mcrr",
    "mcrr2fm",
    "fm2msrr",
    "acquisition",
    "split",
];

/// IGP instances whose stringent rules are acyclic (one flow, the default). The seeds were
/// picked by trying seeds in order when the default was five flows, under which seed 0 gave
/// cyclic rules (exit code 4) for all four; they still succeed with one flow.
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
    assert_eq!(&fields[..6], ["summary", "3", "3", "2", "2", "0"]);
    assert!(fields[6].parse::<f64>().is_ok());

    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../cursor-model/tests/fixtures/fig3.json");
    let r = run(&["synth", s(&fixture), "--summary"]);
    let line = r
        .stderr
        .lines()
        .find(|l| l.starts_with("summary\t"))
        .unwrap();
    let fields: Vec<&str> = line.split('\t').collect();
    assert_eq!(&fields[..6], ["summary", "3", "2", "-", "-", "3"]);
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
    // A cyclic instance (five flows; the default of one flow gives an acyclic one here): the
    // failure message must not depend on the thread count either.
    let cyclic = gen_with(&dir, "double-igp", "abilene", "0", &["--flows", "5"]);
    assert_eq!(
        run(&["synth", s(&cyclic)]).code,
        4,
        "abilene seed 0 with five flows is cyclic"
    );
    instances.push(cyclic);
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
    for name in BGP_SCENARIOS.iter().chain(&["double-igp", "halve-igp"]) {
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
    ] {
        assert!(r.stdout.contains(option), "synth help lists {option}");
    }
    for code in ["  0  ", "  1  ", "  2  ", "  3  ", "  4  "] {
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
