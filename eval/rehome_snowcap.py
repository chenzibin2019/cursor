#!/usr/bin/env python3
"""The paper's figure of FM2MCRR-Rehome (section VII-B-3, "Reconfiguring iBGP and eBGP Sessions
Together"): CURSOR and Snowcap on fm2mcrr-rehome on ba:<n>:3, seed 0, with reachability of every
prefix from every router. The runs are measured with the functions of eval.py, one at a time: use
an otherwise idle machine, and the same one for both tools.

  run      CURSOR: fm2mcrr-rehome and, for reference, fm2mcrr, --reps runs each, one row per run
           -> eval/results/rehome-cursor-runs.csv, env-rehome-cursor.json (machine, commit)
  snowcap  Snowcap on the same instances of fm2mcrr-rehome -> eval/results/rehome-snowcap-runs.csv,
           env-rehome-snowcap.json. PLAN says how often each size runs. This takes hours: runs that
           are already in the CSV are not repeated, so the step can be stopped and started again.
  table    Prints both tools side by side, and writes eval/results/rehome_snowcap.csv, the file
           that the paper's figure script reads (scenario, routers, snowcap_s: the median, the word
           timeout, or empty when Snowcap did not run). Runs nothing.

Snowcap is a baseline outside CURSOR, unmodified; eval/snowcap/src/main.rs says how an instance
maps to its model.

**The two tools do not check the same reachability here.** Snowcap follows the packet hop by hop,
CURSOR takes the path to the egress that the source selects (README, Limits, "Forwarding"). While a
prefix has two egresses, between `up-` and `down-`, routers can select different ones and forward in
a loop, which only Snowcap sees. `snowcap-bridge check` replays CURSOR's order in Snowcap's
simulator; the step snowcap does so once per size up to CHECK_UP_TO routers and records the number
of violating states in rehome-cursor-check.csv.

Columns of the Snowcap runs: the instance's counts from `cursor gen`; modifiers, Snowcap's steps
(one per update here); conditions, of the policy (routers times prefixes); outcome ("order",
"timeout": no order within --snowcap-limit, "no-memory": the memory ran out first); snowcap_s, the
time of `snowcap::synthesize` alone (else the time until the run stopped); replay, "ok" when the
order, replayed on a fresh network, keeps the property after every step; peak_rss_kb, the peak in
RAM, without what was swapped out (so near the size of the RAM, more was in use). Snowcap searches
in a random order that cannot be seeded, so the runs of one instance differ.
"""

import argparse
import csv
import re
import subprocess
import sys
import tempfile
from pathlib import Path
from statistics import median

import eval as harness  # eval/eval.py, next to this file

SIZES = [100, 142, 200, 320, 450, 640, 775, 1000]
# Runs of Snowcap per size; the sizes that are missing do not run. The single run at 320 routers
# reached the 5-hour limit. Snowcap keeps the updates that remain at every step, at least 4 U^2 bytes
# over an order of U updates: 10 GB at 320 routers, 41 GB at 450, 167 GB at 640, 359 GB at 775 and
# 994 GB at 1,000.
PLAN = {100: 5, 142: 5, 200: 3, 320: 1}
CHECK_UP_TO = 200
INSTANCE = ["routers", "links", "sessions", "updates", "ebgp_updates", "property_entries",
            "reflectors", "egresses"]
CURSOR_FIELDS = (["scenario", "topology", "seed", "rep", *INSTANCE, "exit_code", "outcome",
                  "rules", "levels", "engine_s", "wall_s", "peak_rss_kb"]
                 + harness.PHASES + harness.COUNTERS)
SNOWCAP_FIELDS = ["scenario", "topology", "seed", "rep", *INSTANCE, "modifiers", "conditions",
                  "outcome", "snowcap_s", "replay", "peak_rss_kb"]
CHECK_FIELDS = ["scenario", "topology", "seed", "routers", "updates", "states", "violating",
                "first"]
CURSOR_RUNS = harness.RESULTS / "rehome-cursor-runs.csv"
SNOWCAP_RUNS = harness.RESULTS / "rehome-snowcap-runs.csv"
CHECKS = harness.RESULTS / "rehome-cursor-check.csv"
FIGURE_DATA = harness.RESULTS / "rehome_snowcap.csv"
BRIDGE = harness.ROOT / "eval" / "snowcap"
EBGP_RE = re.compile(rb'"id":"(?:up|down)-')


def generate(scenario, n, tmp):
    inp = {"scenario": scenario, "topology": f"ba:{n}:3", "seed": 0, "gen_flags": []}
    counts = harness.generate(inp, tmp / "in.json", tmp)
    if "gen_error" in counts:
        sys.exit(f"rehome_snowcap.py: cursor gen failed: {counts['gen_error']}")
    counts["ebgp_updates"] = len(EBGP_RE.findall((tmp / "in.json").read_bytes()))
    return {"scenario": scenario, "topology": inp["topology"], "seed": 0,
            **{k: counts[k] for k in INSTANCE}}


def run(args):
    harness.write_env("rehome-cursor")
    with open(CURSOR_RUNS, "w", newline="") as f, \
            tempfile.TemporaryDirectory(prefix="cursor-rehome-") as d:
        w = csv.DictWriter(f, fieldnames=CURSOR_FIELDS, lineterminator="\n")
        w.writeheader()
        for n in args.sizes:
            for scenario in ("fm2mcrr-rehome", "fm2mcrr"):
                base, times = generate(scenario, n, Path(d)), []
                for rep in range(1, args.reps + 1):
                    r = harness.synthesize(Path(d) / "in.json", Path(d), [])
                    if r["code"] != 0:
                        sys.exit(f"rehome_snowcap.py: CURSOR, {n} routers: {r['outcome']}")
                    times.append(r["engine_s"])
                    w.writerow({**base, "rep": rep, "exit_code": r["code"],
                                "outcome": r["outcome"], "peak_rss_kb": r["rss_kb"],
                                "wall_s": r["wall_s"],
                                **{k: r.get(k) for k in ("rules", "levels", "engine_s")},
                                **(r.get("phases") or {}), **(r.get("counters") or {})})
                harness.log(f"cursor, {scenario}, {n} routers, {base['updates']} updates: median "
                            f"{1000 * median(times):.2f} ms")


def rows(path):
    if not path.exists():
        return []
    with open(path, newline="") as f:
        return list(csv.DictReader(f))


def appender(path, fields):
    new = not path.exists()
    f = open(path, "a", newline="")
    w = csv.DictWriter(f, fieldnames=fields, lineterminator="\n")
    if new:
        w.writeheader()

    def write(row):
        w.writerow(row)
        f.flush()
    return write


def bridge():
    target = harness.ROOT / "target" / "snowcap"
    subprocess.run(["cargo", "build", "--release", "--quiet", "--locked", "--target-dir",
                    str(target)], cwd=BRIDGE, check=True)
    return str(target / "release" / "snowcap-bridge")


def snowcap(args):
    exe = bridge()
    with open("/proc/meminfo") as f:
        kb = {line.split(":")[0]: int(line.split()[1]) for line in f}
    memory = int(0.92 * 1024 * (kb["MemTotal"] + kb["SwapTotal"]))
    done = {(int(r["routers"]), int(r["rep"])) for r in rows(SNOWCAP_RUNS)}
    checked = {int(r["routers"]) for r in rows(CHECKS)}
    if any((n, rep) not in done for n in args.sizes for rep in range(1, PLAN.get(n, 0) + 1)):
        harness.write_env("rehome-snowcap")
    for n in args.sizes:
        todo = [rep for rep in range(1, PLAN.get(n, 0) + 1) if (n, rep) not in done]
        check = n <= CHECK_UP_TO and n not in checked
        if not todo and not check:
            continue
        with tempfile.TemporaryDirectory(prefix="cursor-rehome-") as d:
            tmp = Path(d)
            base = generate("fm2mcrr-rehome", n, tmp)
            for rep in todo:
                with open(tmp / "out", "w") as out, open(tmp / "err", "w") as err:
                    r = harness.run_process([exe, "synth", str(tmp / "in.json"), "--time-limit",
                                             str(args.snowcap_limit)],
                                            mem_bytes=memory, stdout=out, stderr=err)
                row = {**base, "rep": rep, "peak_rss_kb": r["rss_kb"]}
                errors = (tmp / "err").read_text()
                if r["code"] == 0:
                    outcome, modifiers, conditions, time_s, replay = (
                        (tmp / "out").read_text().rstrip("\n").split("\t"))
                    if outcome not in ("order", "timeout"):
                        sys.exit(f"rehome_snowcap.py: Snowcap: {outcome}: {replay}")
                    row.update(outcome=outcome, modifiers=modifiers, conditions=conditions,
                               snowcap_s=time_s, replay=replay)
                elif "memory allocation of" in errors or r["code"] == -9:  # refused, or OOM killer
                    row.update(outcome="no-memory", snowcap_s=round(r["wall_s"], 1), replay="-")
                else:
                    sys.exit(f"rehome_snowcap.py: Snowcap exited with {r['code']}: {errors[-400:]}")
                appender(SNOWCAP_RUNS, SNOWCAP_FIELDS)(row)
                harness.log(f"snowcap, {n} routers, {base['updates']} updates, run {rep}: "
                            f"{row['outcome']} {float(row['snowcap_s']):.3f} s, replay "
                            f"{row['replay']}, peak {r['rss_kb'] / 2**20:.1f} GiB")
            if check:
                harness.synthesize(tmp / "in.json", tmp, [], out=tmp / "order.json")
                p = subprocess.run([exe, "check", str(tmp / "in.json"), str(tmp / "order.json")],
                                   capture_output=True, text=True)
                states, violating, left, first = p.stdout.rstrip("\n").split("\t")
                if p.returncode not in (0, 1) or left != "left to the target 0":
                    sys.exit(f"rehome_snowcap.py: check: {p.stdout}{p.stderr}")
                row = {**{k: base[k] for k in ("scenario", "topology", "seed", "routers",
                                               "updates")},
                       "states": states.split()[-1], "violating": violating.split()[-1],
                       "first": first}
                appender(CHECKS, CHECK_FIELDS)(row)
                harness.log(f"CURSOR's order at {n} routers in Snowcap's simulator: "
                            f"{row['violating']} of {row['states']} states violate reachability")


def table():
    cursor = {}
    for r in rows(CURSOR_RUNS):
        if r["scenario"] == "fm2mcrr-rehome":
            cursor.setdefault(int(r["routers"]), []).append(r)
    snow = {}
    for r in rows(SNOWCAP_RUNS):
        snow.setdefault(int(r["routers"]), []).append(r)
    checks = {int(r["routers"]): r for r in rows(CHECKS)}
    lines = [
        "| Routers | Updates | Cursor [ms] | Snowcap [s] (min to max, runs) | Snowcap / Cursor "
        "| Snowcap peak RAM, without swap "
        "| States of Cursor's order with a forwarding loop or black hole |",
        "|---|---|---|---|---|---|---|"]
    with open(FIGURE_DATA, "w", newline="") as f:
        w = csv.writer(f, lineterminator="\n")
        w.writerow(["scenario", "routers", "snowcap_s"])
        for n, rs in sorted(cursor.items()):
            t = median(float(r["engine_s"]) for r in rs)
            ss = snow.get(n, [])
            value, cell, ratio, peak = "", "not run", "", ""
            if ss:
                peak = f"{max(int(r['peak_rss_kb']) for r in ss) / 2**20:.1f} GiB"
                bad = {r["outcome"] for r in ss} - {"order"}
                if bad:
                    value = "timeout" if bad == {"timeout"} else ""
                    cell = f"{'/'.join(sorted(bad))} ({float(ss[0]['snowcap_s']):,.0f} s)"
                    ratio = f"> {float(ss[0]['snowcap_s']) / t:,.0f}"
                else:
                    ts = [float(r["snowcap_s"]) for r in ss]
                    value = f"{median(ts):.6f}"
                    cell = f"{median(ts):,.1f} ({min(ts):,.1f} to {max(ts):,.1f}, {len(ts)})"
                    ratio = f"{median(ts) / t:,.0f}"
            w.writerow(["fm2mcrr-rehome", n, value])
            c = checks.get(n)
            loops = f"{int(c['violating']):,} of {int(c['states']):,}" if c else "not checked"
            lines.append(f"| {n:,} | {int(rs[0]['updates']):,} | {1000 * t:.1f} | {cell} "
                         f"| {ratio} | {peak} | {loops} |")
    print("\n".join(lines))  # after the file is complete, in case the reader stops early


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("step", nargs="?", choices=["run", "snowcap", "table"], default="table")
    ap.add_argument("--sizes", type=int, nargs="+", default=SIZES, help="router counts")
    ap.add_argument("--reps", type=int, default=5, help="CURSOR: timed runs per instance (5)")
    ap.add_argument("--snowcap-limit", type=float, default=5 * 3600,
                    help="Snowcap: seconds per run (the paper's 5 hours)")
    args = ap.parse_args()
    if args.step == "table":
        return table()
    harness.build()
    (run if args.step == "run" else snowcap)(args)


if __name__ == "__main__":
    main()
