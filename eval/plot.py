#!/usr/bin/env python3
"""Figures of docs/evaluation.md from the results of eval/eval.py (needs matplotlib).

Usage: python3 eval/plot.py [RESULTS_DIR]

Reads the same results as eval/report.py and writes eval/figures/<name>.pdf and .png. A figure
whose experiment is missing is skipped. Colors, line widths and markers follow one fixed
palette: categorical slots in a fixed order, 2 px lines, markers of 8 px with a 2 px ring in the
surface color, hairline grids, text in two gray inks.
"""

import math
import sys
from collections import Counter, defaultdict
from pathlib import Path

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt  # noqa: E402
from matplotlib.lines import Line2D  # noqa: E402
from matplotlib.patches import Patch, Polygon, Rectangle  # noqa: E402
from matplotlib.ticker import (FuncFormatter, LogFormatterSciNotation, LogLocator,  # noqa: E402
                               NullFormatter)

sys.path.insert(0, str(Path(__file__).resolve().parent))
import report as R  # noqa: E402

FIGURES = R.ROOT / "eval" / "figures"

# Palette (light surface) and marks. Sizes are given in CSS pixels and converted to points.
SURFACE = "#ffffff"
INK = "#191919"
INK2 = "#666666"
GRID = "#e7e7e7"
AXIS = "#c2c2c2"
NEUTRAL = "#b4b4b4"  # "not analysed": no answer, not a category of its own
SLOT = ["#257de0", "#f47230", "#00b894", "#f2a600", "#ee7fac", "#008a17", "#6a4ce2", "#ec4647"]
PT = 0.75  # points per CSS pixel
LINE = 2 * PT
HAIR = 1 * PT
REF = 1.5 * PT
MARK_FILL = 8 * PT
RING = 2 * PT

plt.rcParams.update({
    "font.family": "sans-serif",
    "font.sans-serif": ["DejaVu Sans"],
    "font.size": 8,
    "text.color": INK,
    "axes.facecolor": SURFACE,
    "figure.facecolor": SURFACE,
    "axes.edgecolor": AXIS,
    "axes.linewidth": HAIR,
    "axes.labelcolor": INK2,
    "axes.titlecolor": INK,
    "axes.titlesize": 8.5,
    "axes.titlelocation": "left",
    "axes.spines.top": False,
    "axes.spines.right": False,
    "axes.axisbelow": True,
    "xtick.color": AXIS,
    "ytick.color": AXIS,
    "xtick.labelcolor": INK2,
    "ytick.labelcolor": INK2,
    "xtick.major.width": HAIR,
    "ytick.major.width": HAIR,
    "xtick.minor.width": HAIR,
    "ytick.minor.width": HAIR,
    "grid.color": GRID,
    "grid.linewidth": HAIR,
    "grid.linestyle": "-",
    "legend.frameon": False,
    "legend.fontsize": 8,
    "legend.labelcolor": INK2,
    "lines.linewidth": LINE,
    "lines.solid_capstyle": "round",
    "lines.solid_joinstyle": "round",
    "pdf.fonttype": 42,
    "savefig.dpi": 200,
    "figure.dpi": 100,
})


# ---------------------------------------------------------------------------------------------
# Helpers


def time_label(s, _pos=None):
    if s <= 0:
        return ""
    if s < 1:
        ms = s * 1000
        return f"{ms:g} ms" if ms >= 0.01 else ""
    return f"{s:g} s"


def count_label(v, _pos=None):
    for div, suf in ((1e6, "M"), (1e3, "K")):
        if v >= div:
            return f"{v / div:g}{suf}"
    return f"{v:g}"


def pct_label(v, _pos=None):
    return f"{100 * v:.0f}%"


def log_axis(axis, fmt):
    axis.set_major_locator(LogLocator(base=10, numticks=12))
    axis.set_minor_locator(LogLocator(base=10, subs=range(2, 10), numticks=12))
    axis.set_major_formatter(FuncFormatter(fmt))
    axis.set_minor_formatter(NullFormatter())


def pow10_axis(axis):
    """A log axis labelled 10^k at every decade, minor ticks unlabelled."""
    axis.set_major_locator(LogLocator(base=10, numticks=12))
    axis.set_minor_locator(LogLocator(base=10, subs=range(2, 10), numticks=12))
    axis.set_major_formatter(LogFormatterSciNotation(base=10))
    axis.set_minor_formatter(NullFormatter())


def grid(ax, axis="both"):
    ax.grid(True, which="major", axis=axis)
    ax.tick_params(which="both", length=3)


def dot(ax, x, y, color, label=None, marker="o", zorder=3, line=False, fill=MARK_FILL):
    """Markers of the given fill diameter with a 2 px surface ring (and a 2 px line if asked)."""
    return ax.plot(x, y, marker=marker, ms=fill + RING, mfc=color, mec=SURFACE, mew=RING,
                   color=color, lw=LINE if line else 0, label=label, zorder=zorder)[0]


def ref_line(ax, x, y, text=None, where="end", **kw):
    """Reference line: 1.5 px, dashed, secondary ink, named at one end."""
    ax.plot(x, y, color=INK2, lw=REF, ls=(0, (4, 2.7)), zorder=2, **kw)
    if text:
        i = -1 if where == "end" else 0
        ax.annotate(text, (x[i], y[i]), xytext=(3 if i == -1 else -3, 0),
                    textcoords="offset points", color=INK2, fontsize=7, va="center",
                    ha="left" if i == -1 else "right")


def px_in_data(ax):
    """Data units per CSS pixel along x and y of a linear axes (layout must be fixed)."""
    fig = ax.figure
    box = ax.get_window_extent()
    dpx = fig.dpi / 96
    x0, x1 = ax.get_xlim()
    y0, y1 = ax.get_ylim()
    return abs(x1 - x0) / box.width * dpx, abs(y1 - y0) / box.height * dpx


def end_rounded(x, y, w, h, rx, ry, end):
    """Polygon of a rectangle whose two corners at its data end ("right" or "top") are rounded
    with radii rx and ry (data units, so that the corners are circular on screen)."""
    rx, ry = min(rx, w / 2 if end == "top" else w), min(ry, h / 2 if end == "right" else h)
    pts = []

    def arc(cx, cy, a0, a1, k=8):
        for j in range(k + 1):
            t = math.radians(a0 + (a1 - a0) * j / k)
            pts.append((cx + rx * math.cos(t), cy + ry * math.sin(t)))

    if end == "right":
        pts.append((x, y))
        arc(x + w - rx, y + ry, -90, 0)
        arc(x + w - rx, y + h - ry, 0, 90)
        pts.append((x, y + h))
    else:
        pts.append((x, y))
        pts.append((x + w, y))
        arc(x + w - rx, y + h - ry, 0, 90)
        arc(x + rx, y + h - ry, 90, 180)
    return pts


def stacked_bar(ax, pos, parts, thickness, horizontal=False):
    """A stacked bar: a 2 px surface gap between segments, square at the baseline, a 4 px
    rounded data end. parts: [(length, color)] from the baseline out. Needs fixed linear axes
    limits and a fixed layout (px_in_data)."""
    ux, uy = px_in_data(ax)
    along = ux if horizontal else uy
    parts = [(v, c) for v, c in parts if v > 0]
    last = len(parts) - 1
    lo = pos - thickness / 2
    start = 0.0
    for i, (v, c) in enumerate(parts):
        a, b = start, start + v - (2 * along if i < last else 0)
        start += v
        if b <= a:
            continue
        if horizontal:
            x, y, w, h = a, lo, b - a, thickness
        else:
            x, y, w, h = lo, a, thickness, b - a
        kw = dict(fc=c, ec="none", lw=0, zorder=3, snap=False)
        if i == last:
            ax.add_patch(Polygon(end_rounded(x, y, w, h, 4 * ux, 4 * uy,
                                             "right" if horizontal else "top"), closed=True,
                                 **kw))
        else:
            ax.add_patch(Rectangle((x, y), w, h, **kw))


def save(fig, name):
    FIGURES.mkdir(parents=True, exist_ok=True)
    for ext in ("pdf", "png"):
        fig.savefig(FIGURES / f"{name}.{ext}", facecolor=SURFACE)
    plt.close(fig)
    print(f"wrote {FIGURES / name}.pdf and .png")


def seed_series(recs, key):
    """(median updates, median, min, max) per router count over the seeds' per-input medians."""
    out = []
    for n in sorted({r["n"] for r in recs}):
        rs = [r for r in recs if r["n"] == n]
        v = [R.per_input(r, key) for r in rs]
        v = [x for x in v if x is not None]
        if v:
            out.append((R.median(r["updates"] for r in rs), R.median(v), min(v), max(v)))
    return out


# ---------------------------------------------------------------------------------------------
# E1


def f1_scale(scale):
    """Engine time against updates, one panel per BGP scenario."""
    four = [r for r in scale if r.get("threads") is None and r["outcome"] in R.ORDER]
    scs = [s for s in R.BGP_SCENARIOS if any(r["scenario"] == s for r in four)]
    fig, axes = plt.subplots(2, 4, figsize=(7.2, 4.2), sharex=True, sharey=True)
    fig.subplots_adjust(left=0.085, right=0.99, top=0.82, bottom=0.11, wspace=0.12,
                        hspace=0.38)
    props = [("reach", SLOT[0], "reachability"),
             ("reach+waypoint", SLOT[1], "reachability + waypoint")]
    xs_all = [r["updates"] for r in four]
    ys_all = [R.per_input(r, "engine_s") for r in four]
    xlim = (min(xs_all) / 1.6, max(xs_all) * 1.6)
    ylim = (min(ys_all) / 2.5, max(ys_all) * 4)
    for ax, sc in zip(axes.flat, scs):
        ax.set_title(sc)
        for ps, color, _ in props:
            ser = seed_series([r for r in four if r["scenario"] == sc and r["props"] == ps],
                              "engine_s")
            if not ser:
                continue
            x = [s[0] for s in ser]
            ax.fill_between(x, [s[2] for s in ser], [s[3] for s in ser], color=color,
                            alpha=0.10, lw=0, zorder=1)
            dot(ax, x, [s[1] for s in ser], color, line=True)
        ser = seed_series([r for r in four if r["scenario"] == sc and r["props"] == "reach"],
                          "engine_s")
        if ser:
            # Linear guide through the largest input of the panel's reachability series.
            x1, y1 = ser[-1][0], ser[-1][1]
            gx = [xlim[0] * 1.2, x1]
            ref_line(ax, gx, [y1 * g / x1 for g in gx])
        ax.set_xscale("log")
        ax.set_yscale("log")
        log_axis(ax.xaxis, count_label)
        log_axis(ax.yaxis, time_label)
        ax.set_xlim(*xlim)
        ax.set_ylim(*ylim)
        grid(ax)
    for ax in axes.flat[len(scs):]:
        ax.axis("off")
    for i, ax in enumerate(axes.flat[:len(scs)]):
        if i >= 4 or i + 4 >= len(scs):
            # Bottom row, or a panel with no panel below it: it carries the x axis labels.
            ax.xaxis.set_tick_params(labelbottom=True)
            ax.set_xlabel("updates")
    for ax in axes[:, 0]:
        ax.set_ylabel("engine time")
    handles = [Line2D([], [], color=c, lw=LINE, marker="o", ms=MARK_FILL + RING, mfc=c,
                      mec=SURFACE, mew=RING, label=lab) for _, c, lab in props]
    handles.append(Line2D([], [], color=INK2, lw=REF, ls=(0, (4, 2.7)),
                          label="linear in the updates"))
    handles.append(Patch(fc=SLOT[0], alpha=0.10, label="range over seeds"))
    fig.legend(handles=handles, loc="upper left", ncol=4, bbox_to_anchor=(0.075, 1.0),
               handlelength=2.2, columnspacing=1.6)
    ns = sorted({r["n"] for r in four})
    fig.text(0.085, 0.895, f"BGP migrations on ba:n:3, n = {ns[0]:,} to {ns[-1]:,} routers; "
             "median of seeds 0-2, five runs each; 4 threads", color=INK2, fontsize=7.5)
    save(fig, "f1_scale")


PHASE_GROUPS = [
    ("read and parse", SLOT[0], lambda p: p["time_read"] + p["time_parse"]),
    ("build the model", SLOT[1], lambda p: p["time_lower"]),
    ("analysis (symbolic execution)", SLOT[2],
     lambda p: p["time_synthesize"] - p["time_synth"]),
    ("rules and stringent order", SLOT[3], lambda p: p["time_synth"]),
    ("write the order", SLOT[4], lambda p: p["time_write"]),
]


def f2_phases(scale):
    four = [r for r in scale if r.get("threads") is None and r["scenario"] == "fm2msrr"
            and r["props"] == "reach" and r["outcome"] in R.ORDER]
    ns = sorted({r["n"] for r in four})
    rows = []
    for n in ns:
        rs = [r for r in four if r["n"] == n]
        shares = []
        for _, _, f in PHASE_GROUPS:
            vals = []
            for r in rs:
                for x in r.get("reps", []):
                    if x.get("phases") and x.get("wall_s"):
                        vals.append(f(x["phases"]))
            shares.append(R.median(vals) or 0)
        wall = R.median(R.per_input(r, "wall_s") for r in rs)
        rest = max(0.0, wall - sum(shares))
        rows.append((n, R.median(r["updates"] for r in rs), shares + [rest], wall))
    labels = [g[0] for g in PHASE_GROUPS] + ["process start and exit"]
    colors = [g[1] for g in PHASE_GROUPS] + [NEUTRAL]
    fig, ax = plt.subplots(figsize=(7.2, 3.3))
    fig.subplots_adjust(left=0.2, right=0.9, top=0.8, bottom=0.12)
    ax.set_xlim(0, 1)
    ax.set_ylim(len(rows) - 0.5, -0.5)
    _, uy = px_in_data(ax)
    for i, (n, upd, parts, wall) in enumerate(rows):
        tot = sum(parts)
        stacked_bar(ax, i, [(p / tot, c) for p, c in zip(parts, colors)],
                    thickness=min(0.62, 18 * uy), horizontal=True)
        ax.annotate(R.fmt_time(wall), (1, i), xytext=(5, 0), textcoords="offset points",
                    va="center", ha="left", color=INK, fontsize=7.5, annotation_clip=False)
    ax.set_yticks(range(len(rows)))
    ax.set_yticklabels([f"{n:,} · {R.fmt_int(u)}" for n, u, _, _ in rows])
    ax.tick_params(axis="y", length=0)
    ax.xaxis.set_major_formatter(FuncFormatter(pct_label))
    ax.set_xticks([0, 0.25, 0.5, 0.75, 1])
    grid(ax, "x")
    ax.spines["left"].set_visible(False)
    ax.set_xlabel("share of the whole run")
    ax.annotate("routers · updates", (0, -0.5), xytext=(-8, 9), textcoords="offset points",
                ha="right", va="bottom", color=INK2, fontsize=7.5, annotation_clip=False)
    ax.annotate("whole run", (1, -0.5), xytext=(5, 9), textcoords="offset points",
                ha="left", va="bottom", color=INK2, fontsize=7.5, annotation_clip=False)
    handles = [Patch(fc=c, label=lab) for lab, c in zip(labels, colors)]
    fig.legend(handles=handles, loc="upper left", ncol=3, bbox_to_anchor=(0.01, 1.0),
               handlelength=1.2, columnspacing=1.4)
    save(fig, "f2_phases")


def f3_zoo(corpus):
    """Engine time on the Topology Zoo: against the size, and its distribution."""
    zoo = [r for r in corpus if r["topo_class"] == "zoo" and r["outcome"] != "n/a"]
    if not zoo:
        return
    fams = [("bgp", "BGP migrations", SLOT[0]), ("igp", "IGP reweighting", SLOT[1])]
    fig, (a1, a2) = plt.subplots(1, 2, figsize=(7.2, 3.1))
    fig.subplots_adjust(left=0.1, right=0.98, top=0.82, bottom=0.15, wspace=0.3)
    for fam, lab, c in fams:
        rs = [r for r in zoo if r["family"] == fam]
        dec = [r for r in rs if r["outcome"] in R.ANALYSED and r.get("engine_s") is not None]
        # Dense: small markers (4 px and a 1 px ring), partly transparent, so density shows.
        a1.plot([r["updates"] for r in dec], [r["engine_s"] for r in dec], ls="none",
                marker="o", ms=5 * PT, mfc=c, mec=SURFACE, mew=1 * PT, alpha=0.55,
                zorder=3 if fam == "igp" else 2)
        e = sorted(r["engine_s"] for r in dec)
        if not e:
            continue
        # Share of all inputs of the family (undecided ones never count), so the curve ends
        # at the share that was decided at all.
        a2.step(e, [(i + 1) / len(rs) for i in range(len(e))], where="post", color=c, lw=LINE,
                zorder=3)
        for t in (0.01, 0.1):
            share = sum(1 for v in e if v <= t) / len(rs)
            dot(a2, [t], [share], c, zorder=4)
            # BGP above and left of its dot (over the curve's plateau), IGP below and right
            # (under the rest of its curve).
            a2.annotate(f"{100 * share:.1f}%", (t, share),
                        xytext=(-5, 6) if fam == "bgp" else (6, -7),
                        ha="right" if fam == "bgp" else "left",
                        va="bottom" if fam == "bgp" else "top", textcoords="offset points",
                        fontsize=7, color=INK)
    for ax in (a1, a2):
        ax.set_xscale("log")
        grid(ax)
    a1.set_yscale("log")
    log_axis(a1.xaxis, count_label)
    log_axis(a1.yaxis, time_label)
    log_axis(a2.xaxis, time_label)
    a1.set_xlabel("updates")
    a1.set_ylabel("engine time")
    a2.set_xlabel("engine time")
    a2.set_ylabel("share of the inputs decided")
    a2.set_ylim(0, 1.12)
    a2.set_yticks([0, 0.2, 0.4, 0.6, 0.8, 1])
    a2.yaxis.set_major_formatter(FuncFormatter(pct_label))
    a1.set_title("Engine time against the size of the migration")
    a2.set_title("Inputs decided within a given time")
    for t in (0.01, 0.1):
        a2.axvline(t, color=INK2, lw=REF, ls=(0, (4, 2.7)), zorder=1)
    handles = [Line2D([], [], color=c, lw=LINE, marker="o", ms=MARK_FILL + RING, mfc=c,
                      mec=SURFACE, mew=RING,
                      label=f"{lab} ({sum(1 for r in zoo if r['family'] == f):,} inputs)")
               for f, lab, c in fams]
    fig.legend(handles=handles, loc="upper left", ncol=2, bbox_to_anchor=(0.09, 1.0))
    save(fig, "f3_zoo")


def f4_smt(smt, scale):
    base = {(r["scenario"], r["props"], r["n"]): r for r in scale or []
            if r.get("threads") is None and r["seed"] == 0}
    pts = defaultdict(list)
    over = []
    for r in smt:
        b = base.get((r["scenario"], r["props"], r["n"]))
        x = r.get("rules")
        if not x:
            continue
        z = r["z3"]
        if z["verdict"] in ("sat", "unsat"):
            pts["z3"].append((x, z["s"]))
        elif z["verdict"] == "over-cap":
            over.append(x)
        if b:
            o = R.phase(b, "time_normalize", "time_levels", "time_check")
            e = R.per_input(b, "engine_s")
            if o:
                pts["order"].append((x, o))
            if e:
                pts["engine"].append((x, e))
    fig, ax = plt.subplots(figsize=(4.6, 3.3))
    fig.subplots_adjust(left=0.15, right=0.8, top=0.8, bottom=0.14)
    series = [("z3", "Z3 on the plain formula", SLOT[1]),
              ("engine", "CURSOR, whole engine", SLOT[2]),
              ("order", "CURSOR, stringent ordering", SLOT[0])]
    for key, lab, c in series:
        if pts[key]:
            x, y = zip(*sorted(pts[key]))
            dot(ax, x, y, c, label=lab)
    if over:
        dot(ax, over, [300] * len(over), SLOT[1], marker="^", label="Z3 over the cap")
    ax.set_xscale("log")
    ax.set_yscale("log")
    log_axis(ax.xaxis, count_label)
    log_axis(ax.yaxis, time_label)
    xl = ax.get_xlim()
    if over or any(y > 30 for _, y in pts["z3"]):
        ref_line(ax, [xl[0], xl[1]], [300, 300], "cap, 300 s")
        ax.set_xlim(*xl)
    grid(ax)
    ax.set_xlabel("rules (normalized A-B rules)")
    ax.set_ylabel("time")
    fig.legend(loc="upper left", ncol=2, bbox_to_anchor=(0.01, 1.0), handlelength=1.2)
    save(fig, "f4_smt")


# ---------------------------------------------------------------------------------------------
# E2


OUTCOME_CLASSES = [
    ("stringent rules", SLOT[0], ["stringent"]),
    ("fallback, no solver", SLOT[1], ["decomposition", "greedy"]),
    ("fallback, solver", SLOT[2], ["solver"]),
    ("no safe order", SLOT[3], ["none"]),
    ("not analysed", NEUTRAL, R.NOT_ANALYSED + ["conflict-budget", "unsafe-end"]),
]


def outcome_parts(recs):
    c = Counter(r["outcome"] for r in recs if r["outcome"] != "n/a")
    tot = sum(c.values())
    return [(sum(c[k] for k in ks) / tot if tot else 0, col) for _, col, ks in OUTCOME_CLASSES]


def outcome_legend(fig, y=1.0, x=0.01):
    handles = [Patch(fc=c, label=lab) for lab, c, _ in OUTCOME_CLASSES]
    fig.legend(handles=handles, loc="upper left", ncol=5, bbox_to_anchor=(x, y),
               handlelength=1.2, columnspacing=1.4)


def f5_bgp(corpus):
    """BGP migrations: outcome shares per scenario and property set, by topology class."""
    bgp = [r for r in corpus if r["family"] == "bgp"]
    rows = [(sc, ps) for sc in R.BGP_SCENARIOS for ps in R.PROPSETS
            if any(r["scenario"] == sc and r["props"] == ps for r in bgp)]
    panels = [("Abilene and power-law", lambda r: r["topo_class"] != "zoo"),
              ("Topology Zoo", lambda r: r["topo_class"] == "zoo")]
    height = 0.2 * len(rows) + 1.05
    fig, axes = plt.subplots(1, 2, figsize=(7.2, height), sharey=True)
    fig.subplots_adjust(left=0.3, right=0.97, top=1 - 0.55 / height, bottom=0.45 / height,
                        wspace=0.14)
    for ax, (title, pred) in zip(axes, panels):
        ax.set_xlim(0, 1)
        ax.set_ylim(len(rows) - 0.5, -0.5)
        _, uy = px_in_data(ax)
        for i, (sc, ps) in enumerate(rows):
            recs = [r for r in bgp if r["scenario"] == sc and r["props"] == ps and pred(r)]
            if recs:
                stacked_bar(ax, i, outcome_parts(recs), thickness=min(0.7, 12 * uy),
                            horizontal=True)
        ax.set_title(title)
        ax.xaxis.set_major_formatter(FuncFormatter(pct_label))
        ax.set_xticks([0, 0.5, 1])
        grid(ax, "x")
        ax.spines["left"].set_visible(False)
        ax.tick_params(axis="y", length=0)
        ax.set_xlabel("share of the inputs")
    axes[0].set_yticks(range(len(rows)))
    axes[0].set_yticklabels([f"{sc}, {R.PROP_NAMES[ps]}" for sc, ps in rows])
    outcome_legend(fig)
    save(fig, "f5_bgp")


def f6_igp(corpus):
    """IGP reweighting: outcome shares against the number of waypoint flows."""
    igp = [r for r in corpus if r["family"] == "igp"]
    groups = [("Abilene", lambda r: r["topo_name"] == "abilene"),
              ("ba:50:2", lambda r: r["topo_name"] == "ba:50:2"),
              ("ba:100:3", lambda r: r["topo_name"] == "ba:100:3"),
              ("Topology Zoo", lambda r: r["topo_class"] == "zoo")]
    groups = [(g, p) for g, p in groups if any(p(r) for r in igp)]
    fig, axes = plt.subplots(1, len(groups), figsize=(7.2, 2.9), sharey=True)
    if len(groups) == 1:
        axes = [axes]
    fig.subplots_adjust(left=0.085, right=0.99, top=0.78, bottom=0.17, wspace=0.1)
    for ax, (title, pred) in zip(axes, groups):
        flows = sorted({r["flows"] for r in igp if pred(r)})
        ax.set_ylim(0, 1)
        ax.set_xlim(-0.6, len(flows) - 0.4)
        ux, _ = px_in_data(ax)
        for i, f in enumerate(flows):
            recs = [r for r in igp if pred(r) and r["flows"] == f]
            stacked_bar(ax, i, outcome_parts(recs), thickness=min(0.7, 16 * ux))
        n = Counter(r["flows"] for r in igp if pred(r))
        per = sorted(set(n.values()))
        ax.set_title(f"{title} ({per[0]:,} inputs per bar)" if len(per) == 1 else
                     f"{title} ({per[0]:,}-{per[-1]:,} per bar)", fontsize=8)
        ax.set_xticks(range(len(flows)))
        ax.set_xticklabels([str(f) for f in flows])
        ax.tick_params(axis="x", length=0)
        ax.spines["bottom"].set_visible(False)
        ax.yaxis.set_major_formatter(FuncFormatter(pct_label))
        ax.set_yticks([0, 0.25, 0.5, 0.75, 1])
        grid(ax, "y")
        ax.set_xlabel("waypoint flows")
    axes[0].set_ylabel("share of the inputs")
    outcome_legend(fig, x=0.075)
    fig.text(0.075, 0.855, "double-igp and halve-igp together", color=INK2, fontsize=7.5)
    save(fig, "f6_igp")


# ---------------------------------------------------------------------------------------------
# E3


def f7_fallback(fb):
    groups = [("settled without the solver", SLOT[0], ["decomposition", "greedy"]),
              ("solver: an order", SLOT[1], ["solver"]),
              ("no safe order", SLOT[2], ["none"])]
    fig, ax = plt.subplots(figsize=(4.6, 3.5))
    fig.subplots_adjust(left=0.15, right=0.95, top=0.8, bottom=0.14)
    allv = []
    for lab, c, ks in groups:
        pts = []
        for r in fb:
            if r["outcome"] not in ks or not r.get("z3"):
                continue
            y = R.median(x["fb_s"] for x in r["reps"])
            z = r["z3"]
            if y is None or z["verdict"] not in ("sat", "unsat"):
                continue
            pts.append((z["s"], y))
        if pts:
            x, y = zip(*pts)
            allv += list(x) + list(y)
            dot(ax, x, y, c, label=f"{lab} ({len(pts):,})")
    if not allv:
        plt.close(fig)
        return
    ax.set_xscale("log")
    ax.set_yscale("log")
    lo, hi = min(allv) / 2, max(allv) * 2
    ref_line(ax, [lo, hi], [lo, hi], "equal time")
    ax.set_xlim(lo, hi * 3)
    ax.set_ylim(lo, hi * 3)
    log_axis(ax.xaxis, time_label)
    log_axis(ax.yaxis, time_label)
    grid(ax)
    ax.set_xlabel("Z3 on the plain formula")
    ax.set_ylabel("CURSOR's fallback")
    fig.legend(loc="upper left", ncol=1, bbox_to_anchor=(0.01, 1.0), handlelength=1.2)
    save(fig, "f7_fallback")


# ---------------------------------------------------------------------------------------------
# The corpus again under the learn search of the fallback


def f8_corpus_learn(recs):
    """Synthesis time against the number of updates, every input the analysis decided, with the
    learn search of the fallback (eval.py corpus-learn)."""
    dec = [r for r in recs if r["outcome"] in R.ANALYSED and r.get("engine_s") is not None]
    if not dec:
        return
    fams = [("bgp", "BGP scenarios", SLOT[0]), ("igp", "IGP scenarios", SLOT[1])]
    fig, ax = plt.subplots(figsize=(4.6, 3.2))
    fig.subplots_adjust(left=0.15, right=0.97, top=0.97, bottom=0.14)
    for fam, _, c in fams:
        rs = [r for r in dec if r["family"] == fam]
        # Dense: small markers (4 px and a 1 px ring), partly transparent, so density shows.
        ax.plot([r["updates"] for r in rs], [r["engine_s"] for r in rs], ls="none", marker="o",
                ms=5 * PT, mfc=c, mec=SURFACE, mew=1 * PT, alpha=0.55,
                zorder=3 if fam == "igp" else 2)
    ax.set_xscale("log")
    ax.set_yscale("log")
    top = max(r["engine_s"] for r in dec)
    ax.set_xlim(1, 10 ** max(6, math.ceil(math.log10(max(r["updates"] for r in dec)))))
    low = min(r["engine_s"] for r in dec if r["engine_s"] > 0)
    ax.set_ylim(10 ** min(-4, math.floor(math.log10(low))),
                10 ** max(2, math.ceil(math.log10(top))))
    pow10_axis(ax.xaxis)
    pow10_axis(ax.yaxis)
    grid(ax)
    ax.set_xlabel("Number of updates")
    ax.set_ylabel("Synthesis time [s]")
    handles = [Line2D([], [], ls="none", marker="o", ms=MARK_FILL + RING, mfc=c, mec=SURFACE,
                      mew=RING,
                      label=f"{lab} ({sum(1 for r in dec if r['family'] == f):,})")
               for f, lab, c in fams]
    # Lower right: no input of either family is that fast at that size.
    ax.legend(handles=handles, loc="lower right")
    save(fig, "f8_corpus_learn")


def f11_corpus_end_to_end(learned, unlimited):
    """Synthesis time against the number of updates, every corpus input end to end: those the
    corpus run decided as corpus-learn ran them, the others with the corpus run's limits raised
    (eval.py corpus-unlimited), marked as diamonds."""
    recs = R.end_to_end(learned, unlimited)
    dec = [r for r in recs if r["outcome"] in R.ANALYSED and r.get("engine_s") is not None]
    if not dec:
        return
    # Runs with the limits raised that ended before a result (still running at the time limit
    # of their last pass, or at the node budget or the memory stop): plotted at the time they
    # stopped, a lower bound of their synthesis time.
    stopped = [r for r in unlimited if r["outcome"] not in R.ANALYSED and r.get("wall_s")
               and r.get("updates")]
    caps = [r["cap_s"] for r in stopped if r["outcome"] == "time-cap" and r.get("cap_s")]
    fams = [("bgp", "BGP scenarios", SLOT[0]), ("igp", "IGP scenarios", SLOT[1])]
    fig, ax = plt.subplots(figsize=(4.6, 3.6))
    fig.subplots_adjust(left=0.15, right=0.97, top=0.83, bottom=0.12)
    for fam, _, c in fams:
        rs = [r for r in dec if r["family"] == fam and r["exp"] != "corpus-unlimited"]
        ax.plot([r["updates"] for r in rs], [r["engine_s"] for r in rs], ls="none", marker="o",
                ms=5 * PT, mfc=c, mec=SURFACE, mew=1 * PT, alpha=0.55,
                zorder=3 if fam == "igp" else 2)
    # The inputs that needed the limits lifted: fewer, so larger, opaque and on top.
    for fam, _, c in fams:
        rs = [r for r in dec if r["family"] == fam and r["exp"] == "corpus-unlimited"]
        ax.plot([r["updates"] for r in rs], [r["engine_s"] for r in rs], ls="none", marker="D",
                ms=6 * PT, mfc=c, mec=INK, mew=0.75 * PT, zorder=5, clip_on=False)
        rs = [r for r in stopped if r["family"] == fam]
        ax.plot([r["updates"] for r in rs], [r["wall_s"] for r in rs], ls="none", marker="^",
                ms=6 * PT, mfc=SURFACE, mec=c, mew=1.25 * PT, zorder=4, clip_on=False)
    ax.set_xscale("log")
    ax.set_yscale("log")
    top = max([r["engine_s"] for r in dec] + [r["wall_s"] for r in stopped])
    ax.set_xlim(1, 10 ** max(6, math.ceil(math.log10(max(r["updates"] for r in dec)))))
    low = min(r["engine_s"] for r in dec if r["engine_s"] > 0)
    ax.set_ylim(10 ** min(-4, math.floor(math.log10(low))),
                10 ** max(2, math.ceil(math.log10(top))))
    pow10_axis(ax.xaxis)
    pow10_axis(ax.yaxis)
    grid(ax)
    if caps:
        # The longest time limit: the inputs still running then sit on this line.
        cap = max(caps)
        ax.axhline(cap, color=INK2, lw=REF, ls=(0, (4, 2.7)), zorder=2)
        ax.annotate(f"{cap / 3600:g} h limit" if cap >= 3600 else f"{cap / 60:g} min limit",
                    (ax.get_xlim()[0], cap), xytext=(3, 2), textcoords="offset points",
                    color=INK2, fontsize=7, ha="left", va="bottom")
    ax.set_xlabel("Number of updates")
    ax.set_ylabel("Synthesis time [s]")
    lifted = sum(1 for r in dec if r["exp"] == "corpus-unlimited")
    handles = [Line2D([], [], ls="none", marker="o", ms=MARK_FILL + RING, mfc=c, mec=SURFACE,
                      mew=RING,
                      label=f"{lab} ({sum(1 for r in dec if r['family'] == f):,})")
               for f, lab, c in fams]
    handles.append(Line2D([], [], ls="none", marker="D", ms=6 * PT, mfc="none", mec=INK,
                          mew=0.75 * PT,
                          label=f"analysed only with the limits raised ({lifted:,})"))
    if stopped:
        handles.append(Line2D([], [], ls="none", marker="^", ms=6 * PT, mfc=SURFACE, mec=INK,
                              mew=1.25 * PT,
                              label=f"not finished: time at the stop ({len(stopped):,})"))
    # Above the plot, the families in one row and each marker in a row of its own: the points
    # fill every corner once the slowest inputs are in.
    rows = [handles[:2]] + [[h] for h in handles[2:]]
    fig.subplots_adjust(top=0.83 - 0.05 * (len(rows) - 2))
    for k, row in enumerate(rows):
        leg = ax.legend(handles=row, loc="lower left",
                        bbox_to_anchor=(0, 1.01 + 0.065 * (len(rows) - 1 - k)), ncol=len(row),
                        borderaxespad=0, columnspacing=1.2, handletextpad=0.4)
        ax.add_artist(leg)
    save(fig, "f11_corpus_end_to_end")


def main():
    results = Path(sys.argv[1]) if len(sys.argv) > 1 else R.ROOT / "eval" / "results"
    corpus = R.load(results, "corpus")
    fb = R.load(results, "fallback")
    scale = R.load(results, "scale")
    smt = R.load(results, "smt")
    corpus_learn = R.load(results, "corpus-learn")
    corpus_unlimited = R.load(results, "corpus-unlimited")
    if scale:
        f1_scale(scale)
        f2_phases(scale)
    if corpus:
        f3_zoo(corpus)
        f5_bgp(corpus)
        f6_igp(corpus)
    if smt:
        f4_smt(smt, scale)
    if fb:
        f7_fallback(fb)
    if corpus_learn:
        f8_corpus_learn(corpus_learn)
    if corpus_learn and corpus_unlimited:
        f11_corpus_end_to_end(corpus_learn, corpus_unlimited)


if __name__ == "__main__":
    main()
