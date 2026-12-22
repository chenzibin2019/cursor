#!/usr/bin/env python3
"""CURSOR's curves of the paper's Fig. 11 (section VII-C, scalability): fm2msrr on power-law
topologies (ba:<n>:3) as the number of updates grows, (a) with reachability and (b) with the
waypoint. Snowcap is not run here. The runs are measured with the functions of eval.py.

  run    Every input --reps times, one run at a time (use an otherwise idle machine), one CSV row
         per run -> eval/results/fig11-cursor-runs.csv; the machine and the commit
         -> eval/results/env-fig11-cursor.json
  plot   The figure from the CSV (needs matplotlib) -> eval/figures/fig11_cursor.pdf and .png,
         and a table of the plotted values on standard output. Runs nothing.

run and plot by default.

The x axis is the paper's, the number of updates. The generator behind the published figure is
not in this repository: its points lie at 0.7 n^2 + 0.5 n updates (a) and 1.2 n^2 (b) for n = 15,
25, 50, 150, 250, 500, where `cursor gen` gives about n^2 / 2. SIZES therefore holds the router
counts whose instances have the published numbers of updates (within 4%, and within 1% from 3,000
updates up), not the published router counts.

(b) asks for the waypoint alone, read as the paper words it, "require the egress point to always
be chosen": `gen --primary-prefix --waypoints-only`, `synth --egress-waypoints` (README, "The
waypoint property, in two readings").

Columns: panel; target_updates, the published number of updates; the instance's counts from
`cursor gen`; exit code and outcome of `cursor synth` ("stringent": ordered by the stringent
rules); engine_s, the synthesis itself (the figure's y axis, and the time in the README's scaling
table); wall_s, the whole process, which also reads the instance and writes the order;
peak_rss_kb; the phase times in seconds and the counters of `--stats`.
"""

import argparse
import csv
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


def points():
    """Per panel and size: median updates, and median, smallest and largest engine time."""
    with open(RUNS, newline="") as f:
        rows = list(csv.DictReader(f))
    out = {}
    for panel, (_, sizes) in SIZES.items():
        for target, n in sizes.items():
            cell = [r for r in rows
                    if r["panel"] == panel and int(r["target_updates"]) == target]
            bad = [r for r in cell if r["exit_code"] != "0"]
            if bad or not cell:
                sys.exit(f"fig11.py: {panel}, {target} updates: {len(bad)} of {len(cell)} runs "
                         "without an order")
            t = [float(r["engine_s"]) for r in cell]
            out.setdefault(panel, []).append({
                "target": target, "routers": n, "runs": len(cell),
                "updates": median(int(r["updates"]) for r in cell),
                "t": median(t), "lo": min(t), "hi": max(t),
                "wall": median(float(r["wall_s"]) for r in cell)})
    return out


def plot():
    import matplotlib
    matplotlib.use("Agg")
    import matplotlib.pyplot as plt
    from matplotlib.ticker import FuncFormatter, LogLocator, MultipleLocator, NullFormatter

    pts = points()
    red, ink, axis, grid = "#9e2a2b", "#191919", "#8c8c8c", "#e6e6e6"  # as in the paper's plots
    plt.rcParams.update({
        "font.family": "STIXGeneral", "mathtext.fontset": "stix", "font.size": 8,
        "text.color": ink, "axes.labelcolor": ink, "axes.edgecolor": axis, "axes.linewidth": 0.6,
        "axes.spines.top": False, "axes.spines.right": False, "axes.axisbelow": True,
        "xtick.color": axis, "ytick.color": axis, "xtick.labelcolor": ink, "ytick.labelcolor": ink,
        "xtick.major.width": 0.6, "ytick.major.width": 0.6, "ytick.minor.width": 0.4,
        "pdf.fonttype": 42, "savefig.dpi": 300})
    fig, axes = plt.subplots(1, 2, figsize=(5.0, 2.1), sharey=True, layout="constrained")
    for ax, (panel, ps), tag, xmax in zip(axes, pts.items(), "ab", (200e3, 340e3)):
        x, t = [p["updates"] for p in ps], [p["t"] for p in ps]
        ax.grid(True, which="major", color=grid, linewidth=0.5)
        ax.errorbar(x, t, yerr=[[p["t"] - p["lo"] for p in ps], [p["hi"] - p["t"] for p in ps]],
                    color=red, linewidth=1.2, elinewidth=0.7, capsize=1.6, capthick=0.7,
                    marker="o", markersize=4.2, markeredgecolor="white", markeredgewidth=0.6)
        last = ps[-1]
        ax.annotate(f"{1000 * last['t']:.0f} ms", (x[-1], last["hi"]), xytext=(0, 4),
                    textcoords="offset points", ha="center", va="bottom")
        ax.set_yscale("log")
        ax.set_ylim(1e-4, 1)
        ax.set_xlim(-0.03 * xmax, xmax)
        ax.xaxis.set_major_locator(MultipleLocator(100e3))
        ax.xaxis.set_major_formatter(FuncFormatter(lambda v, _: f"{v:,.0f}"))
        ax.yaxis.set_major_locator(LogLocator(10))
        ax.yaxis.set_minor_formatter(NullFormatter())
        ax.set_xlabel(f"Number of updates\n({tag}) {panel.capitalize()}")
    axes[0].set_ylabel("Synthesis time [s]")
    FIGURES.mkdir(parents=True, exist_ok=True)
    for ext in ("pdf", "png"):
        fig.savefig(FIGURES / f"fig11_cursor.{ext}")

    print(f"{'panel':13}{'published x':>12}{'updates':>9}{'routers':>8}{'runs':>5}"
          f"{'engine ms: median':>19}{'min':>8}{'max':>8}{'whole run ms':>14}")
    for panel, ps in pts.items():
        for p in ps:
            print(f"{panel:13}{p['target']:>12,}{p['updates']:>9,.0f}{p['routers']:>8}{p['runs']:>5}"
                  f"{1000 * p['t']:>19.2f}{1000 * p['lo']:>8.2f}{1000 * p['hi']:>8.2f}"
                  f"{1000 * p['wall']:>14.1f}")


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("step", nargs="?", choices=["all", "run", "plot"], default="all")
    ap.add_argument("--seeds", type=int, default=5, help="instances per size: seeds 0.. (5)")
    ap.add_argument("--reps", type=int, default=5, help="timed runs per instance (5)")
    args = ap.parse_args()
    if args.step != "plot":
        harness.build()
        run(args)
    if args.step != "run":
        plot()


if __name__ == "__main__":
    main()
