#!/usr/bin/env python3
"""Synthesis time of the hardware refresh of a Clos fabric (`clos-refresh`), one row per run.

Usage, from the root of the repository after `cargo build --release --locked`:
    python3 eval/clos.py [--pods 8 16 ...] [--reps 3] [--threads 4] [--cap 1800]

Two instances per number of pods: one spine replaced in each of planes 0 and 1 (variant `default`,
2 spines) and two in each (`spine-swaps-2`, 4 spines). The fallback uses the tool's default, the
learn search, which hands a component to the solver after 1,000 dead ends: `dead_ends`, `handoffs`
and `fallback_step` say whether it did. (`scripts/clos.sh` and `eval.synthesize` select the solver
search unless told otherwise, so neither is used here.)

Writes to eval/results (or $EVAL_RESULTS):
    clos-cursor-runs.csv   every run; a second call skips the runs that the file already has
    clos_refresh_raw.csv   per instance the run with the smallest engine_ms, and the median
    env-clos-cursor*.json  machine, versions and commit
"""

import argparse
import csv
import json
import re
import sys
import tempfile
from pathlib import Path
from statistics import median

import eval as harness  # eval/eval.py, next to this file

PODS = [8, 16, 32, 48, 64, 96, 128, 192, 256]
VARIANTS = {"default": 1, "spine-swaps-2": 2}  # variant: spines replaced per plane
GEN = re.compile(
    r"(\d+) routers, (\d+) links, (\d+) updates, (\d+) property entries, (\d+) spines replaced .*?"
    r"(\d+) fabric switches replaced, at least (\d+) of (\d+) paths")
COUNTS = ["routers", "links", "updates", "rack_pairs", "spines_replaced",
          "fabric_switches_replaced", "min_paths", "paths_between_pods"]
LEARN = ["dead_ends", "handoffs", "learnt_rules", "learn_rounds"]
PHASES = [k for k in harness.PHASES]
FIELDS = (["variant", "pods", "rep", *COUNTS, "rules", "levels", "exit_code", "fallback_step",
           "engine_ms", "wall_ms", "peak_rss_mb", "fallback_ms", "graphs", *LEARN,
           "solver_rounds", "conflicts", "cubes", "clauses", "threads"]
          + [p.replace("time_", "") + "_ms" for p in PHASES])
RUNS = harness.RESULTS / "clos-cursor-runs.csv"
BEST = harness.RESULTS / "clos_refresh_raw.csv"


def ms(seconds):
    return None if seconds is None else round(1000 * seconds, 3)


def generate(variant, pods, path, tmp):
    err = tmp / "gen.err"
    with open(err, "w") as f:
        r = harness.run_process(
            [str(harness.CURSOR), "gen", "clos-refresh", "--topology", f"clos:{pods}",
             "--spine-swaps", str(VARIANTS[variant]), "-o", str(path)], stderr=f)
    m = GEN.search(err.read_text(errors="replace"))
    if r["code"] != 0 or not m:
        sys.exit(f"clos.py: cursor gen failed on {variant}, {pods} pods: {err.read_text()[-400:]}")
    return dict(zip(COUNTS, map(int, m.groups())))


def synthesize(instance, tmp, args):
    out, err = tmp / "out.json", tmp / "synth.err"
    out.unlink(missing_ok=True)
    with open(err, "w") as f:
        r = harness.run_process(
            [str(harness.CURSOR), "synth", str(instance), "--threads", str(args.threads),
             "--fallback-search", "learn", "--stats", "--summary", "-o", str(out)],
            cap=args.cap, stderr=f)
    text = err.read_text(errors="replace")
    row = {"exit_code": r["code"], "wall_ms": ms(r["wall_s"]),
           "peak_rss_mb": round(r["rss_kb"] / 1024, 1) if r["rss_kb"] else None}
    line = next((x.split("\t") for x in text.splitlines() if x.startswith("summary\t")), None)
    if line:
        row.update(rules=line[3], levels=line[4], engine_ms=ms(float(line[6])),
                   fallback_step=line[7])
    if r["code"] != 0:
        harness.log(f"  exit {r['code']} {'(stopped: ' + r['stopped'] + ')' if r['stopped'] else ''}"
                    f": {text.strip()[-300:]}")
        return row
    st = json.loads(out.read_text())["stats"]
    fb = st.get("fallback") or {}
    learn = fb.get("learn")
    if fb and learn is None:
        sys.exit("clos.py: the learn search did not run; check --fallback-search")
    row.update({k: (learn or {}).get(k) for k in LEARN})
    row.update(fallback_ms=ms(fb.get("time")), graphs=fb.get("graphs"),
               solver_rounds=fb.get("solver_rounds"), conflicts=fb.get("conflicts"),
               cubes=st.get("cubes"), clauses=st.get("clauses"), threads=st.get("threads"))
    row.update({p.replace("time_", "") + "_ms": ms(st.get(p)) for p in PHASES})
    return row


def summarize():
    groups = {}
    for r in csv.DictReader(open(RUNS, newline="")):
        groups.setdefault((r["variant"], int(r["pods"])), []).append(r)
    rows = []
    for key in sorted(groups):
        good = [r for r in groups[key] if r["exit_code"] == "0"]
        best = min(good, key=lambda r: float(r["engine_ms"])) if good else groups[key][0]
        rows.append({**{k: v for k, v in best.items() if k != "rep"}, "runs": len(good),
                     "engine_ms_median":
                         round(median(float(r["engine_ms"]) for r in good), 3) if good else None})
    fields = [f for f in FIELDS if f != "rep"] + ["runs", "engine_ms_median"]
    with open(BEST, "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=fields, lineterminator="\n")
        w.writeheader()
        w.writerows(rows)
    harness.log("variant        pods  fastest_ms   median_ms  runs  step    dead_ends handoffs  peak_MB")
    for r in rows:
        harness.log(f"{r['variant']:13} {r['pods']:>5} {r['engine_ms'] or '-':>11} "
                    f"{r['engine_ms_median'] or '-':>11} {r['runs']:>5}  {r['fallback_step'] or '-':7} "
                    f"{r['dead_ends'] or '-':>8} {r['handoffs'] or '-':>8} {r['peak_rss_mb']:>8}")


def main():
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--pods", type=int, nargs="+", default=PODS)
    p.add_argument("--reps", type=int, default=3)
    p.add_argument("--threads", type=int, default=4)
    p.add_argument("--cap", type=float, default=1800.0, help="seconds after which a run is stopped")
    args = p.parse_args()
    env = harness.write_env("clos-cursor")
    harness.log(f"{env['cpu']}, {env['cores']} cores, commit {env['commit']}, dirty {env['dirty']}")
    done = set()
    if RUNS.exists():
        done = {(r["variant"], int(r["pods"]), int(r["rep"]))
                for r in csv.DictReader(open(RUNS, newline=""))}
    with open(RUNS, "a", newline="") as f, tempfile.TemporaryDirectory(prefix="clos-") as d:
        tmp = Path(d)
        w = csv.DictWriter(f, fieldnames=FIELDS, lineterminator="\n")
        if not done and f.tell() == 0:
            w.writeheader()
        counts = {}
        # One pass over all instances after the other, so that a slow phase of the machine does
        # not hit every run of one instance.
        for rep in range(1, args.reps + 1):
            for pods in args.pods:
                for variant in VARIANTS:
                    if (variant, pods, rep) in done:
                        continue
                    path = tmp / f"{variant}-{pods}.json"
                    if (variant, pods) not in counts:
                        counts[variant, pods] = generate(variant, pods, path, tmp)
                    row = {"variant": variant, "pods": pods, "rep": rep, **counts[variant, pods],
                           **synthesize(path, tmp, args)}
                    w.writerow(row)
                    f.flush()
                    harness.log(f"rep {rep} {variant} {pods} pods: engine {row.get('engine_ms')} ms, "
                                f"{row.get('fallback_step')}, dead ends {row.get('dead_ends')}")
    summarize()


if __name__ == "__main__":
    main()
