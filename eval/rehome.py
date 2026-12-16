#!/usr/bin/env python3
"""Raw data of the fm2mcrr-rehome experiments (README, "iBGP and eBGP changes together") as CSV.
Python 3 standard library only; the runs are measured with the functions of eval.py, so engine
time, whole run and peak memory mean the same as in the other experiments.

  runs   Every timed `cursor synth` run of the time table: fm2mcrr-rehome and, for reference,
         fm2mcrr (the same instance without the eBGP moves) on ba:<n>:3, --reps runs each, with
         --stats. One row per run: the instance's counts, the outcome, engine time, wall time of
         the process, peak resident set size, the phase times and the counters.
         -> eval/results/rehome-runs.csv
  plans  The plans of the rehome_plans example (test code that checks orders against the derived
         rules; nothing is simulated), --plans per size. One row per plan and combination, and
         one per fixed plan: safe or not, and the rule broken.
         -> eval/results/rehome-plans.csv

Both by default. The machine and the commit go to eval/results/env-rehome.json. A rerun
replaces the files; $EVAL_RESULTS redirects them, as for eval.py. Run on an otherwise idle
machine: the runs come first, and the plans after them.
"""

import argparse
import csv
import re
import subprocess
import sys
import tempfile
from pathlib import Path

import eval as harness  # eval/eval.py, next to this file

SIZES = [100, 142, 200, 320, 450, 640, 775, 1000]
SCENARIOS = ["fm2mcrr-rehome", "fm2mcrr"]
PLANS = harness.target_dir() / "release" / "examples" / "rehome_plans"

RUN_FIELDS = (
    ["scenario", "topology", "seed", "rep", "routers", "links", "sessions", "updates",
     "ebgp_updates", "property_entries", "reflectors", "egresses", "exit_code", "outcome",
     "rules", "levels", "engine_s", "wall_s", "peak_rss_kb"]
    + harness.PHASES + harness.COUNTERS
)
EBGP_RE = re.compile(rb'"id":"(?:up|down)-')


def build():
    for args in (["-p", "cursor-cli"], ["-p", "cursor-testkit", "--example", "rehome_plans"]):
        subprocess.run(["cargo", "build", "--release", "--quiet", *args], cwd=harness.ROOT,
                       check=True)


def run_times(args, path):
    with open(path, "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=RUN_FIELDS, lineterminator="\n")
        w.writeheader()
        for n in args.sizes:
            for scenario in SCENARIOS:
                inp = {"scenario": scenario, "topology": f"ba:{n}:3", "seed": args.seed,
                       "gen_flags": []}
                with tempfile.TemporaryDirectory(prefix="cursor-rehome-") as d:
                    tmp = Path(d)
                    instance = tmp / "in.json"
                    counts = harness.generate(inp, instance, tmp)
                    if "gen_error" in counts:
                        sys.exit(f"rehome.py: cursor gen failed: {counts['gen_error']}")
                    ebgp = len(EBGP_RE.findall(instance.read_bytes()))
                    best = None
                    for rep in range(1, args.reps + 1):
                        r = harness.synthesize(instance, tmp, [])
                        row = {"scenario": scenario, "topology": inp["topology"],
                               "seed": args.seed, "rep": rep, "ebgp_updates": ebgp,
                               "exit_code": r["code"], "outcome": r["outcome"],
                               "peak_rss_kb": r["rss_kb"]}
                        for k in ("links", "sessions", "property_entries", "reflectors",
                                  "egresses"):
                            row[k] = counts[k]
                        for k in ("routers", "updates", "rules", "levels", "engine_s",
                                  "wall_s"):
                            row[k] = r.get(k)
                        row.update(r.get("phases") or {})
                        row.update(r.get("counters") or {})
                        w.writerow(row)
                        f.flush()
                        if r.get("engine_s") is not None:
                            best = min(best or r["engine_s"], r["engine_s"])
                        if r["code"] != 0:
                            break
                harness.log(f"runs: {scenario} ba:{n}:3: {r['outcome']}, {r.get('updates')} "
                            f"updates, {r.get('rules')} rules, best engine {best} s")


def run_plans(args, path):
    header = None
    with open(path, "w", newline="") as out:
        for n in args.sizes:
            with tempfile.TemporaryDirectory(prefix="cursor-rehome-") as d:
                part = Path(d) / "plans.csv"
                cmd = [str(PLANS), f"ba:{n}:3", "--seed", str(args.seed), "--plans",
                       str(args.plans), "--csv", str(part)]
                subprocess.run(cmd, cwd=harness.ROOT, check=True, stdout=subprocess.DEVNULL)
                lines = part.read_text().splitlines(keepends=True)
            if header is None:
                header = lines[0]
                out.write(header)
            elif lines[0] != header:
                sys.exit("rehome.py: rehome_plans wrote a different header")
            out.writelines(lines[1:])
            out.flush()
            harness.log(f"plans: ba:{n}:3: {len(lines) - 1} rows")


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("experiment", nargs="?", choices=["all", "runs", "plans"], default="all")
    ap.add_argument("--sizes", type=int, nargs="+", default=SIZES,
                    help="router counts (default: those of the scaling table)")
    ap.add_argument("--reps", type=int, default=5, help="timed runs per instance (5)")
    ap.add_argument("--seed", type=int, default=0, help="cursor gen --seed (0)")
    ap.add_argument("--plans", type=int, default=300, help="random plans per size (300)")
    ap.add_argument("--no-build", action="store_true", help="use the binaries as they are")
    args = ap.parse_args()
    if not args.no_build:
        build()
    for b in (harness.CURSOR, PLANS):
        if not b.exists():
            sys.exit(f"rehome.py: {b} not found")
    env = harness.write_env("rehome")
    if env["dirty"]:
        harness.log("rehome.py: note: the working tree has uncommitted changes to tracked files")
    harness.RESULTS.mkdir(parents=True, exist_ok=True)
    if args.experiment in ("all", "runs"):
        run_times(args, harness.RESULTS / "rehome-runs.csv")
    if args.experiment in ("all", "plans"):
        run_plans(args, harness.RESULTS / "rehome-plans.csv")


if __name__ == "__main__":
    main()
