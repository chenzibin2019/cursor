#!/usr/bin/env python3
"""The paper's Fig. 11 (section VII-C, scalability): CURSOR and Snowcap on fm2msrr on power-law
topologies (ba:<n>:3) as the number of updates grows, (a) with reachability and (b) with the
waypoint. The runs are measured with the functions of eval.py, one at a time: use an otherwise
idle machine, and the same one for both tools.

  run      CURSOR: every input --reps times, one CSV row per run
           -> eval/results/fig11-cursor-runs.csv, env-fig11-cursor.json (machine, commit)
  snowcap  Snowcap on the same instances -> eval/results/fig11-snowcap-runs.csv,
           env-fig11-snowcap.json. snowcap_plan() says how often each size runs. This takes hours:
           runs that are already in the CSV are not repeated, so the step can be stopped and
           started again; delete the CSV to start over.
  plot     The figure from the two CSVs (needs matplotlib) -> eval/figures/fig11.pdf and .png, and
           a table of the plotted values on standard output. Runs nothing.

run and plot by default.

Snowcap is a baseline outside CURSOR. eval/snowcap hands it the instances of `cursor gen`; its
src/main.rs says how they map to Snowcap's model. Snowcap itself is unmodified, in a release build.

The x axis is the paper's, the number of updates. The generator behind the published figure is
not in this repository: its points lie at 0.7 n^2 + 0.5 n updates (a) and 1.2 n^2 (b) for n = 15,
25, 50, 150, 250, 500, where `cursor gen` gives about n^2 / 2. SIZES therefore holds the router
counts whose instances have the published numbers of updates (within 4%, and within 1% from 3,000
updates up), not the published router counts.

(b) asks for the waypoint alone, read as the paper words it, "require the egress point to always
be chosen": `gen --primary-prefix --waypoints-only`, `synth --egress-waypoints` (README, "The
waypoint property, in two readings").

Columns of the CURSOR runs: panel; target_updates, the published number of updates; the instance's
counts from `cursor gen`; exit code and outcome of `cursor synth` ("stringent": ordered by the
stringent rules); engine_s, the synthesis itself (the figure's y axis, and the time in the README's
scaling table); wall_s, the whole process, which also reads the instance and writes the order;
peak_rss_kb; the phase times in seconds and the counters of `--stats`.

Columns of the Snowcap runs: the same up to the instance's counts; modifiers, the number of steps
of Snowcap (a link's weight is one update for CURSOR and two directed weights for Snowcap);
outcome ("order", "timeout": no order within --snowcap-limit, "no-memory": the machine's memory ran
out first); snowcap_s, the time of `snowcap::synthesize` alone (the figure's y axis; for "timeout"
and "no-memory", the time until the run stopped); replay, "ok" when the order, replayed on a fresh
network, keeps the property after every step ("-": not replayed). Snowcap searches in a random order
that cannot be seeded, so the runs of one instance differ.
"""

import argparse
import csv
import math
import subprocess
import sys
import tempfile
from pathlib import Path
from statistics import median

import eval as harness  # eval/eval.py, next to this file

# panel: (property set of eval.py, {published number of updates: routers})
SIZES = {
    "reachability": ("reach", {165: 18, 450: 30, 1775: 59, 15825: 177, 43875: 295, 175250: 591}),
    "waypoint": ("waypoint-egress",
                 {270: 23, 750: 38, 3000: 77, 27000: 231, 75000: 386, 300000: 774}),
}
INSTANCE = ["routers", "links", "sessions", "updates", "property_entries", "reflectors", "egresses"]
FIELDS = (["panel", "target_updates", "scenario", "topology", "seed", "rep", *INSTANCE,
           "exit_code", "outcome", "rules", "levels", "engine_s", "wall_s", "peak_rss_kb"]
          + harness.PHASES + harness.COUNTERS)
RUNS = harness.RESULTS / "fig11-cursor-runs.csv"
SNOWCAP_FIELDS = ["panel", "target_updates", "scenario", "topology", "seed", "rep", *INSTANCE,
                  "modifiers", "outcome", "snowcap_s", "replay"]
SNOWCAP_RUNS = harness.RESULTS / "fig11-snowcap-runs.csv"
BRIDGE = harness.ROOT / "eval" / "snowcap"
FIGURES = harness.ROOT / "eval" / "figures"


def run(args):
    env = harness.write_env("fig11-cursor")
    if env["dirty"]:
        harness.log("fig11.py: note: the working tree has uncommitted changes to tracked files")
    with open(RUNS, "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=FIELDS, lineterminator="\n")
        w.writeheader()
        for panel, (props, sizes) in SIZES.items():
            gen_flags, synth_flags = harness.PROPSETS[props]
            for target, n in sizes.items():
                times = []
                for seed in range(args.seeds):
                    inp = {"scenario": "fm2msrr", "topology": f"ba:{n}:3", "seed": seed,
                           "gen_flags": gen_flags}
                    with tempfile.TemporaryDirectory(prefix="cursor-fig11-") as d:
                        tmp = Path(d)
                        counts = harness.generate(inp, tmp / "in.json", tmp)
                        if "gen_error" in counts:
                            sys.exit(f"fig11.py: cursor gen failed: {counts['gen_error']}")
                        for rep in range(1, args.reps + 1):
                            r = harness.synthesize(tmp / "in.json", tmp,
                                                   [*synth_flags, "--fallback-search", "learn"])
                            row = {"panel": panel, "target_updates": target,
                                   "scenario": inp["scenario"], "topology": inp["topology"],
                                   "seed": seed, "rep": rep, "exit_code": r["code"],
                                   "outcome": r["outcome"], "peak_rss_kb": r["rss_kb"],
                                   "wall_s": r["wall_s"]}
                            row.update({k: counts[k] for k in INSTANCE})
                            row.update({k: r.get(k) for k in ("rules", "levels", "engine_s")})
                            row.update(r.get("phases") or {})
                            row.update(r.get("counters") or {})
                            w.writerow(row)
                            if r["code"] == 0:
                                times.append(r["engine_s"])
                            else:
                                harness.log(f"fig11.py: {panel} ba:{n}:3 seed {seed}: "
                                            f"{r['outcome']}")
                f.flush()
                if times:
                    harness.log(f"{panel} ba:{n}:3: {counts['updates']} updates, {len(times)} runs "
                                f"with an order, median engine {1000 * median(times):.2f} ms")


def snowcap_plan(target):
    """(seeds, runs per instance) of Snowcap: a run takes seconds up to 3,000 updates, minutes at
    15,825 and 27,000, and up to hours at 43,875 and 75,000, which also need about 40 GB of memory
    and swap. The two largest sizes are not run: Snowcap keeps the updates that remain at every
    step, at least 4 U^2 bytes for U updates, which is 120 GB and 360 GB."""
    return ((5, 5) if target <= 3000 else (5, 1) if target <= 27000 else
            (1, 1) if target <= 75000 else (0, 0))


def snowcap(args):
    target_dir = harness.ROOT / "target" / "snowcap"
    subprocess.run(["cargo", "build", "--release", "--quiet", "--locked",
                    "--target-dir", str(target_dir)], cwd=BRIDGE, check=True)
    bridge = target_dir / "release" / "snowcap-bridge"
    with open("/proc/meminfo") as f:
        kb = {line.split(":")[0]: int(line.split()[1]) for line in f}
    memory = int(0.92 * 1024 * (kb["MemTotal"] + kb["SwapTotal"]))
    done = set()
    if SNOWCAP_RUNS.exists():
        with open(SNOWCAP_RUNS, newline="") as f:
            done = {(r["panel"], int(r["target_updates"]), int(r["seed"]), int(r["rep"]))
                    for r in csv.DictReader(f)}
    # By size, so that a stopped run has both panels of the small sizes.
    todo = [(panel, target, n, seed, rep)
            for sizes in zip(*([(p, t, n) for t, n in s.items()] for p, (_, s) in SIZES.items()))
            for panel, target, n in sizes if not args.up_to or target <= args.up_to
            if args.panel in (None, panel)
            for seed in range(snowcap_plan(target)[0])
            for rep in range(1, snowcap_plan(target)[1] + 1)
            if (panel, target, seed, rep) not in done]
    if not todo:
        return
    harness.write_env("fig11-snowcap")
    with open(SNOWCAP_RUNS, "a", newline="") as f, \
            tempfile.TemporaryDirectory(prefix="cursor-fig11-") as d:
        tmp = Path(d)
        w = csv.DictWriter(f, fieldnames=SNOWCAP_FIELDS, lineterminator="\n")
        if not done:
            w.writeheader()
        generated = None
        for panel, target, n, seed, rep in todo:
            inp = {"scenario": "fm2msrr", "topology": f"ba:{n}:3", "seed": seed,
                   "gen_flags": harness.PROPSETS[SIZES[panel][0]][0]}
            if generated != (panel, target, seed):
                counts = harness.generate(inp, tmp / "in.json", tmp)
                if "gen_error" in counts:
                    sys.exit(f"fig11.py: cursor gen failed: {counts['gen_error']}")
                generated = (panel, target, seed)
            with open(tmp / "out", "w") as out, open(tmp / "err", "w") as err:
                r = harness.run_process([str(bridge), "synth", str(tmp / "in.json"),
                                         "--time-limit", str(args.snowcap_limit)],
                                        mem_bytes=memory, stdout=out, stderr=err)
            row = {"panel": panel, "target_updates": target, "scenario": inp["scenario"],
                   "topology": inp["topology"], "seed": seed, "rep": rep,
                   **{k: counts[k] for k in INSTANCE}}
            text, errors = (tmp / "out").read_text(), (tmp / "err").read_text()
            if r["code"] == 0:
                outcome, modifiers, _, time_s, replay = text.rstrip("\n").split("\t")
                if outcome not in ("order", "timeout"):
                    sys.exit(f"fig11.py: Snowcap: {text}")
                row.update(outcome=outcome, modifiers=modifiers, snowcap_s=time_s, replay=replay)
            elif "memory allocation of" in errors or r["code"] == -9:  # refused, or the OOM killer
                row.update(outcome="no-memory", snowcap_s=round(r["wall_s"], 1), replay="-")
            else:
                sys.exit(f"fig11.py: Snowcap exited with {r['code']}: {errors[-400:]}")
            w.writerow(row)
            f.flush()
            harness.log(f"snowcap, {panel}, {counts['updates']} updates, seed {seed}, run {rep}: "
                        f"{row['outcome']} {float(row['snowcap_s']):.3f} s, replay {row['replay']}")


def points():
    """Per tool, panel and size with an order: the median updates, and the median, smallest and
    largest synthesis time. A size of Snowcap counts only if every run found an order."""
    out = {}
    for tool, path, time in (("cursor", RUNS, "engine_s"), ("snowcap", SNOWCAP_RUNS, "snowcap_s")):
        rows = []
        if path.exists():
            with open(path, newline="") as f:
                rows = list(csv.DictReader(f))
        for panel, (_, sizes) in SIZES.items():
            for target, n in sizes.items():
                cell = [r for r in rows
                        if r["panel"] == panel and int(r["target_updates"]) == target]
                if tool == "cursor":
                    bad = [r for r in cell if r["exit_code"] != "0"]
                    if bad or not cell:
                        sys.exit(f"fig11.py: {panel}, {target} updates: {len(bad)} of {len(cell)} "
                                 "runs without an order")
                elif not cell or any(r["outcome"] != "order" for r in cell):
                    continue
                t = [float(r[time]) for r in cell]
                out.setdefault(panel, {}).setdefault(tool, []).append({
                    "target": target, "routers": n, "runs": len(cell),
                    "updates": median({r["seed"]: int(r["updates"]) for r in cell}.values()),
                    "t": median(t), "lo": min(t), "hi": max(t)})
    return out


def seconds(t):
    return (f"{1000 * t:.0f} ms" if t < 0.95 else f"{t:.1f} s" if t < 9.5 else f"{t:,.0f} s"
            if t < 7200 else f"{t / 3600:.1f} h")


def plot():
    import matplotlib
    matplotlib.use("Agg")
    import matplotlib.pyplot as plt
    from matplotlib.ticker import FuncFormatter, LogLocator, MultipleLocator, NullFormatter

    pts = points()
    ink, axis, grid = "#191919", "#8c8c8c", "#e6e6e6"  # as in the paper's plots
    tools = {"snowcap": ("Snowcap", "#d68a00", "s"), "cursor": ("Cursor", "#9e2a2b", "o")}
    plt.rcParams.update({
        "font.family": "STIXGeneral", "mathtext.fontset": "stix", "font.size": 8,
        "text.color": ink, "axes.labelcolor": ink, "axes.edgecolor": axis, "axes.linewidth": 0.6,
        "axes.spines.top": False, "axes.spines.right": False, "axes.axisbelow": True,
        "xtick.color": axis, "ytick.color": axis, "xtick.labelcolor": ink, "ytick.labelcolor": ink,
        "xtick.major.width": 0.6, "ytick.major.width": 0.6, "ytick.minor.width": 0.4,
        "pdf.fonttype": 42, "savefig.dpi": 300})
    fig, axes = plt.subplots(1, 2, figsize=(5.0, 2.3), sharey=True, layout="constrained")
    top = max(p["hi"] for panel in pts.values() for ps in panel.values() for p in ps)
    for ax, (panel, curves), tag, xmax in zip(axes, pts.items(), "ab", (200e3, 340e3)):
        ax.grid(True, which="major", color=grid, linewidth=0.5)
        for tool, (label, color, marker) in tools.items():
            ps = curves.get(tool)
            if not ps:
                continue
            x, t = [p["updates"] for p in ps], [p["t"] for p in ps]
            ax.errorbar(x, t, yerr=[[p["t"] - p["lo"] for p in ps], [p["hi"] - p["t"] for p in ps]],
                        color=color, linewidth=1.2, elinewidth=0.7, capsize=1.6, capthick=0.7,
                        marker=marker, markersize=4.2, markeredgecolor="white",
                        markeredgewidth=0.6, label=label)
            ax.annotate(seconds(t[-1]), (x[-1], ps[-1]["hi"]), xytext=(0, 4),
                        textcoords="offset points", ha="center", va="bottom")
        ax.set_yscale("log")
        ax.set_ylim(1e-4, 10 ** math.ceil(math.log10(10 * top)))
        ax.set_xlim(-0.03 * xmax, xmax)
        ax.xaxis.set_major_locator(MultipleLocator(100e3))
        ax.xaxis.set_major_formatter(FuncFormatter(lambda v, _: f"{v:,.0f}"))
        ax.yaxis.set_major_locator(LogLocator(10, numticks=12))
        ax.yaxis.set_minor_formatter(NullFormatter())
        ax.set_xlabel(f"Number of updates\n({tag}) {panel.capitalize()}")
    axes[0].set_ylabel("Synthesis time [s]")
    fig.legend(*axes[0].get_legend_handles_labels(), loc="outside upper center", ncols=2,
               frameon=False)
    FIGURES.mkdir(parents=True, exist_ok=True)
    for ext in ("pdf", "png"):
        fig.savefig(FIGURES / f"fig11.{ext}")

    print(f"{'panel':13}{'tool':8}{'published x':>12}{'updates':>9}{'routers':>8}{'runs':>5}"
          f"{'median s':>14}{'min':>12}{'max':>12}{'Snowcap / Cursor':>18}")
    for panel, curves in pts.items():
        cursor = {p["target"]: p["t"] for p in curves["cursor"]}
        for tool, ps in curves.items():
            for p in ps:
                ratio = f"{p['t'] / cursor[p['target']]:,.1f}" if tool == "snowcap" else ""
                print(f"{panel:13}{tool:8}{p['target']:>12,}{p['updates']:>9,.0f}{p['routers']:>8}"
                      f"{p['runs']:>5}{p['t']:>14.5f}{p['lo']:>12.5f}{p['hi']:>12.5f}{ratio:>18}")


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("step", nargs="?", choices=["all", "run", "snowcap", "plot"], default="all")
    ap.add_argument("--seeds", type=int, default=5, help="CURSOR: instances per size (5)")
    ap.add_argument("--reps", type=int, default=5, help="CURSOR: timed runs per instance (5)")
    ap.add_argument("--snowcap-limit", type=float, default=5 * 3600,
                    help="Snowcap: seconds per run (the paper's 5 hours)")
    ap.add_argument("--up-to", type=int, help="Snowcap: only sizes with at most this many updates")
    ap.add_argument("--panel", choices=list(SIZES), help="Snowcap: only this panel")
    args = ap.parse_args()
    if args.step != "plot":
        harness.build()
    if args.step in ("all", "run"):
        run(args)
    if args.step == "snowcap":
        snowcap(args)
    if args.step in ("all", "plot"):
        plot()


if __name__ == "__main__":
    main()
