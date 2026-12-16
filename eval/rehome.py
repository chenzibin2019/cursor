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

  table  Prints the README's tables of fm2mcrr-rehome from the two files (best of the runs per
         cell; the phases and cubes of the largest size). Runs nothing.

runs and plans by default. The machine and the commit go to eval/results/env-rehome.json. A
rerun replaces the files; $EVAL_RESULTS redirects them, as for eval.py. Run on an otherwise
idle machine: the runs come first, and the plans after them.

Columns of rehome-runs.csv: the instance's counts from `cursor gen` (routers, links, iBGP
sessions, updates, of which eBGP: the up-/down- updates, property entries, reflectors, egress
routers); exit code and outcome of `cursor synth`; rules and levels; engine_s, the engine call
(time_synthesize); wall_s, the whole process; peak_rss_kb, its peak resident set size; then the
phase times in seconds (time_*: read, parse and lower before the engine, write after it; the
engine's own phases between them, time_synth = normalize + levels + check) and the counters of
`--stats`. Columns of rehome-plans.csv: see crates/cursor-testkit/examples/rehome_plans.rs.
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


def best(rows, key):
    return min(float(r[key]) for r in rows)


def ms(seconds):
    x = seconds * 1000
    return f"{x:.1f} ms" if x < 10 else f"{x:.0f} ms" if x < 1000 else f"{seconds:.2f} s"


def table():
    """The README's tables of fm2mcrr-rehome, from the CSV files as they are."""
    with open(harness.RESULTS / "rehome-runs.csv", newline="") as f:
        runs = list(csv.DictReader(f))
    by = {}
    for r in runs:
        by.setdefault((r["scenario"], int(r["routers"])), []).append(r)
    sizes = sorted({n for _, n in by})
    print("| Routers | Updates (eBGP) | Rules | Levels | Engine | Whole run | `fm2mcrr`: engine "
          "| `fm2mcrr`: rules |")
    print("|---|---|---|---|---|---|---|---|")
    for n in sizes:
        a, b = by[("fm2mcrr-rehome", n)], by[("fm2mcrr", n)]
        if any(r["exit_code"] != "0" for r in a + b):
            sys.exit(f"rehome.py: a run at {n} routers did not exit with 0")
        print(f"| {n:,} | {int(a[0]['updates']):,} ({int(a[0]['ebgp_updates']):,}) "
              f"| {int(a[0]['rules']):,} | {a[0]['levels']} | {ms(best(a, 'engine_s'))} "
              f"| {ms(best(a, 'wall_s'))} | {ms(best(b, 'engine_s'))} | {int(b[0]['rules']):,} |")
    n = sizes[-1]
    a, b = by[("fm2mcrr-rehome", n)], by[("fm2mcrr", n)]
    fast = min(a, key=lambda r: float(r["engine_s"]))

    def t(*keys):
        return sum(float(fast[k]) for k in keys)

    model = t("time_read", "time_parse", "time_lower")
    symbolic = t("time_slice", "time_rmg", "time_run", "time_cover", "time_rerun", "time_merge")
    print(f"\nAt {n:,} routers, the run with the smallest engine time: reading and building the "
          f"model {model:.2f} s, symbolic execution and covers {symbolic:.2f} s, normalizing the "
          f"rules {t('time_normalize'):.2f} s, levels and the final check "
          f"{t('time_levels', 'time_check'):.2f} s. Cubes {int(a[0]['cubes']):,} against "
          f"{int(b[0]['cubes']):,} in fm2mcrr; engine "
          f"{best(a, 'engine_s') / best(b, 'engine_s'):.1f} times that of fm2mcrr (best of each).")

    with open(harness.RESULTS / "rehome-plans.csv", newline="") as f:
        plans = list(csv.DictReader(f))
    combos = ["ibgp-then-moves", "move-after-old-edge-window", "moves-then-ibgp",
              "move-at-random-point"]
    print("\n| Routers | Rules: sessions only / eBGP only / both | iBGP plan, then the moves "
          "| Each move after its old edge router's window | The moves, then the iBGP plan "
          "| Each move at a random point |")
    print("|---|---|---|---|---|---|")
    fixed = {}
    for n in sorted({int(p["routers"]) for p in plans}):
        rows = [p for p in plans if int(p["routers"]) == n]
        r0 = rows[0]
        s, e, both = (int(r0[k]) for k in ("rules_sessions_only", "rules_ebgp_only",
                                             "rules_both"))
        cells = []
        for c in combos:
            cs = [p for p in rows if p["combination"] == c]
            cells.append(f"{sum(p['safe'] == '1' for p in cs)} of {len(cs)} safe")
        print(f"| {n:,} | {s:,} / {e:,} / {both:,} ({round(100 * both / (s + e + both))}% both) "
              f"| {' | '.join(cells)} |")
        for p in rows:
            if p["plan"] == "fixed":
                fixed.setdefault(p["combination"], []).append(p["safe"] == "1")
    print("\nFixed plans, safe at how many of the sizes:")
    for c, ok in fixed.items():
        print(f"  {c}: {sum(ok)} of {len(ok)}")


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("experiment", nargs="?", choices=["all", "runs", "plans", "table"],
                    default="all")
    ap.add_argument("--sizes", type=int, nargs="+", default=SIZES,
                    help="router counts (default: those of the scaling table)")
    ap.add_argument("--reps", type=int, default=5, help="timed runs per instance (5)")
    ap.add_argument("--seed", type=int, default=0, help="cursor gen --seed (0)")
    ap.add_argument("--plans", type=int, default=300, help="random plans per size (300)")
    ap.add_argument("--no-build", action="store_true", help="use the binaries as they are")
    args = ap.parse_args()
    if args.experiment == "table":
        return table()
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
