#!/usr/bin/env python3
"""Tables of docs/evaluation.md from the results of eval/eval.py. Python 3 standard library only.

Usage: python3 eval/report.py [RESULTS_DIR]

Reads <experiment>.jsonl (or .jsonl.gz) from RESULTS_DIR (default eval/results) and writes every
table as Markdown, CSV and LaTeX to eval/tables/<name>.{md,csv,tex}. A missing experiment is
skipped. Rates are reported per family (BGP migrations, IGP reweighting) and never blended
across families.
"""

import csv
import gzip
import io
import json
import math
import re
import statistics
import sys
from collections import Counter, defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TABLES = ROOT / "eval" / "tables"

ORDER = ["stringent", "decomposition", "greedy", "solver"]
CYCLIC = ["decomposition", "greedy", "solver", "none", "conflict-budget"]
ANALYSED = ORDER + ["none", "conflict-budget"]
NOT_ANALYSED = ["cube-budget", "node-budget", "time-cap", "error"]
BGP_SCENARIOS = ["fm2scrr", "scrr2fm", "fm2mcrr", "mcrr2fm", "fm2msrr", "acquisition", "split"]
IGP_SCENARIOS = ["double-igp", "halve-igp"]
PROPSETS = ["reach", "reach+waypoint", "waypoint-eq9", "waypoint-egress"]
CLASSES = ["abilene", "power-law", "zoo"]
CLASS_NAMES = {"abilene": "Abilene", "power-law": "power-law", "zoo": "Topology Zoo"}
PROP_NAMES = {
    "reach": "reachability",
    "reach+waypoint": "reachability + waypoint",
    "waypoint-eq9": "waypoint only (Eq. 9)",
    "waypoint-egress": "waypoint only (egress)",
}


def load(results, name):
    for suffix, opener in ((".jsonl", open), (".jsonl.gz", gzip.open)):
        path = results / f"{name}{suffix}"
        if path.exists():
            with opener(path, "rt") as f:
                return [json.loads(line) for line in f if line.strip()]
    return None


# ---------------------------------------------------------------------------------------------
# Formatting


def fmt_int(v):
    return "" if v is None else f"{round(v):,}"


def fmt_pct(v):
    return "" if v is None else f"{100 * v:.1f}%"


def fmt_time(s):
    """Seconds as ms below one second, else s, three significant figures."""
    if s is None:
        return ""
    if s < 1:
        ms = s * 1000
        if ms < 1:
            return f"{ms:.2f} ms"
        if ms < 10:
            return f"{ms:.1f} ms"
        return f"{ms:.0f} ms"
    return f"{s:.2f} s" if s < 10 else f"{s:.1f} s"


def fmt_range(lo, hi, f):
    if lo is None:
        return ""
    return f(lo) if f(lo) == f(hi) else f"{f(lo)} – {f(hi)}"


def median(xs):
    xs = [x for x in xs if x is not None]
    return statistics.median(xs) if xs else None


def quantile(xs, q):
    xs = sorted(x for x in xs if x is not None)
    if not xs:
        return None
    k = min(len(xs) - 1, max(0, math.ceil(q * len(xs)) - 1))
    return xs[k]


class Table:
    """Rows of strings with a header; written as Markdown, CSV and LaTeX."""

    def __init__(self, name, title, header, note=""):
        self.name, self.title, self.header, self.note = name, title, header, note
        self.rows = []

    def add(self, *cells):
        assert len(cells) == len(self.header), (self.name, cells)
        self.rows.append(["" if c is None else str(c) for c in cells])

    def markdown(self):
        out = [f"**{self.title}**", ""]
        out.append("| " + " | ".join(self.header) + " |")
        out.append("|" + "|".join("---" for _ in self.header) + "|")
        for r in self.rows:
            out.append("| " + " | ".join(c.replace("|", "\\|") for c in r) + " |")
        if self.note:
            out += ["", self.note]
        return "\n".join(out) + "\n"

    def csv(self):
        buf = io.StringIO()
        w = csv.writer(buf, lineterminator="\n")
        w.writerow(self.header)
        w.writerows(self.rows)
        return buf.getvalue()

    def latex(self):
        def esc(s):
            for a, b in (("\\", r"\textbackslash{}"), ("&", r"\&"), ("%", r"\%"), ("_", r"\_"),
                         ("#", r"\#"), ("–", "--"), ("≤", r"$\le$"), ("×", r"$\times$")):
                s = s.replace(a, b)
            return s
        cols = "l" + "r" * (len(self.header) - 1)
        out = [f"% {self.title}", rf"\begin{{tabular}}{{{cols}}}", r"\toprule",
               " & ".join(esc(h) for h in self.header) + r" \\", r"\midrule"]
        out += [" & ".join(esc(c) for c in r) + r" \\" for r in self.rows]
        out += [r"\bottomrule", r"\end{tabular}"]
        return "\n".join(out) + "\n"

    def write(self):
        TABLES.mkdir(parents=True, exist_ok=True)
        (TABLES / f"{self.name}.md").write_text(self.markdown())
        (TABLES / f"{self.name}.csv").write_text(self.csv())
        (TABLES / f"{self.name}.tex").write_text(self.latex())


# ---------------------------------------------------------------------------------------------
# E2: outcomes of the corpus


def tally(recs):
    c = Counter(r["outcome"] for r in recs)
    analysed = [r for r in recs if r["outcome"] in ANALYSED]
    with_order = [r for r in analysed if r["outcome"] in ORDER]
    nontrivial = [r for r in analysed if (r.get("rules") or 0) > 0]
    return {
        "inputs": len(recs),
        "na": c["n/a"],
        "analysed": len(analysed),
        "trivial": len(analysed) - len(nontrivial),
        "stringent": c["stringent"],
        "nosolver": c["decomposition"] + c["greedy"],
        "solver": c["solver"],
        "none": c["none"],
        "budget": c["conflict-budget"],
        "unsafe": c["unsafe-end"],
        "notanalysed": sum(c[k] for k in NOT_ANALYSED),
        "stringent_rate": c["stringent"] / len(analysed) if analysed else None,
        "stringent_rate_nontrivial": (
            sum(1 for r in nontrivial if r["outcome"] == "stringent") / len(nontrivial)
            if nontrivial else None),
        "fail_with_order": (
            (len(with_order) - c["stringent"]) / len(with_order) if with_order else None),
        "solver_rate": (c["solver"] + c["none"] + c["conflict-budget"]) / len(analysed)
        if analysed else None,
        "none_rate": c["none"] / len(analysed) if analysed else None,
    }


OUTCOME_HEADER = ["inputs", "analysed", "of them trivial", "stringent rules",
                  "fallback, no solver", "fallback, solver", "no safe order",
                  "not analysed", "stringent share", "stringent share, non-trivial",
                  "stringent fails where an order exists", "solver called"]


def outcome_cells(t):
    return [fmt_int(t["inputs"] - t["na"]), fmt_int(t["analysed"]), fmt_int(t["trivial"]),
            fmt_int(t["stringent"]), fmt_int(t["nosolver"]), fmt_int(t["solver"]),
            fmt_int(t["none"]), fmt_int(t["notanalysed"] + t["unsafe"] + t["budget"]),
            fmt_pct(t["stringent_rate"]), fmt_pct(t["stringent_rate_nontrivial"]),
            fmt_pct(t["fail_with_order"]), fmt_pct(t["solver_rate"])]


OUTCOME_NOTE = (
    "*Analysed*: a rule set was derived and ordered (the stringent rules, the fallback, or a "
    "proof that no safe order exists). *Trivial*: no rule at all, so every order is safe. "
    "*Fallback, no solver*: settled by the decomposition or the greedy order. *Not analysed*: "
    "a cube or BDD node budget, the limit of 60 s per input, the fallback's conflict budget, or "
    "an end configuration that is itself unsafe. Shares are of the analysed inputs; *stringent "
    "fails where an order "
    "exists* is of the analysed inputs that have a safe order; *solver called* counts the "
    "solver's orders and its proofs that none exists. Inputs the generator cannot build "
    "(for example, too few waypoint flows on a tiny network) are left out.")


def zoo_latest(recs):
    """The Topology Zoo records of the latest snapshot of each network only. A file name that
    ends in digits is a dated snapshot (Garr199901 to Garr201201: 31 files of one network)."""
    best = {}
    for name in {r["topo_name"] for r in recs if r["topo_class"] == "zoo"}:
        m = re.match(r"(.*?)(\d*)$", name)
        stem, num = m.group(1), int(m.group(2) or -1)
        if stem not in best or num > best[stem][0]:
            best[stem] = (num, name)
    keep = {name for _, name in best.values()}
    return [r for r in recs if r["topo_name"] in keep]


def e2_tables(corpus):
    tables = []
    # Per family and topology class: the headline rows (never blended across families).
    zoo_note = (" *Topology Zoo, one snapshot per network*: of the files that are dated "
                "snapshots of one network (31 of Garr, 9 of Cesnet, ...), only the latest.")
    t = Table("e2_families", "E2. Outcomes by family and topology class",
              ["family", "topologies"] + OUTCOME_HEADER, OUTCOME_NOTE + zoo_note)
    for fam, name in (("bgp", "BGP migrations"), ("igp", "IGP reweighting")):
        for cls in CLASSES + ["zoo-latest", None]:
            if cls == "zoo-latest":
                recs = zoo_latest([r for r in corpus if r["family"] == fam])
                label = "Topology Zoo, one snapshot per network"
            else:
                recs = [r for r in corpus if r["family"] == fam and (cls is None or
                                                                     r["topo_class"] == cls)]
                label = CLASS_NAMES.get(cls, "all")
            if recs:
                t.add(name, label, *outcome_cells(tally(recs)))
    tables.append(t)

    # BGP: per scenario and property set.
    t = Table("e2_bgp", "E2. BGP migrations: outcomes by scenario and property set",
              ["scenario", "properties"] + OUTCOME_HEADER, OUTCOME_NOTE)
    for sc in BGP_SCENARIOS:
        for ps in PROPSETS:
            recs = [r for r in corpus if r["scenario"] == sc and r["props"] == ps]
            if recs:
                t.add(sc, PROP_NAMES[ps], *outcome_cells(tally(recs)))
    tables.append(t)

    # BGP: per property set and topology class.
    t = Table("e2_bgp_classes",
              "E2. BGP migrations: outcomes by property set and topology class",
              ["properties", "topologies"] + OUTCOME_HEADER, OUTCOME_NOTE)
    for ps in PROPSETS:
        for cls in CLASSES:
            recs = [r for r in corpus if r["family"] == "bgp" and r["props"] == ps
                    and r["topo_class"] == cls]
            if recs:
                t.add(PROP_NAMES[ps], CLASS_NAMES[cls], *outcome_cells(tally(recs)))
    tables.append(t)

    # IGP: per flow count and topology (power-law topologies separately: they differ in size).
    t = Table("e2_igp", "E2. IGP reweighting: outcomes by number of waypoint flows",
              ["scenario", "topologies", "flows"] + OUTCOME_HEADER, OUTCOME_NOTE)
    topo_groups = [("Abilene", lambda r: r["topo_name"] == "abilene"),
                   ("ba:50:2", lambda r: r["topo_name"] == "ba:50:2"),
                   ("ba:100:3", lambda r: r["topo_name"] == "ba:100:3"),
                   ("Topology Zoo", lambda r: r["topo_class"] == "zoo")]
    for sc in IGP_SCENARIOS:
        for gname, pred in topo_groups:
            flows = sorted({r["flows"] for r in corpus if r["scenario"] == sc and pred(r)})
            for f in flows:
                recs = [r for r in corpus if r["scenario"] == sc and pred(r) and r["flows"] == f]
                t.add(sc, gname, f, *outcome_cells(tally(recs)))
    tables.append(t)

    # The cells that scripts/fallback.sh measured for the README, to compare with it.
    t = Table("e2_readme_cells",
              "E2. Cells that the README's fallback table also has (double-igp)",
              ["topology", "flows", "inputs", "stringent", "decomposition", "greedy", "solver",
               "no safe order", "not analysed"],
              "README, \"The fallback on the A-B rules\" (seeds 0-19; 0-9 on ba:100:3).")
    for topo in ("abilene", "ba:50:2", "ba:100:3"):
        for f in (1, 5, 10, 20, 50):
            recs = [r for r in corpus if r["scenario"] == "double-igp" and r["topo_name"] == topo
                    and r["flows"] == f]
            if not recs:
                continue
            c = Counter(r["outcome"] for r in recs)
            t.add(topo, f, len(recs), c["stringent"], c["decomposition"], c["greedy"],
                  c["solver"], c["none"],
                  sum(c[k] for k in NOT_ANALYSED + ["conflict-budget", "unsafe-end"]))
    tables.append(t)
    return tables


# ---------------------------------------------------------------------------------------------
# E3: the fallback


def e3_tables(fb):
    tables = []
    groups = []
    for fam, name in (("bgp", "BGP migrations"), ("igp", "IGP reweighting")):
        for cls in CLASSES:
            recs = [r for r in fb if r["family"] == fam and r["topo_class"] == cls]
            if recs:
                groups.append((name, CLASS_NAMES[cls], recs))
        recs = [r for r in fb if r["family"] == fam]
        if recs:
            groups.append((name, "all", recs))

    t = Table("e3_fallback", "E3. The fallback on every input with cyclic stringent rules",
              ["family", "topologies", "inputs", "order: decomposition", "order: greedy",
               "order: solver", "no safe order", "budget", "fallback time, median",
               "fallback time, max", "share of the engine time, median", "levels, median"],
              "Times are the median over the repetitions of an input, then the median or "
              "maximum over the inputs. The share is the fallback's time divided by the whole "
              "engine time of the input (the analysis included).")
    for name, cls, recs in groups:
        c = Counter(r["outcome"] for r in recs)
        fbt = [median(x["fb_s"] for x in r["reps"]) for r in recs]
        share = [median(x["fb_s"] / x["engine_s"] for x in r["reps"]
                        if x["fb_s"] is not None and x["engine_s"]) for r in recs]
        lv = [r["levels"] for r in recs if r["outcome"] in ORDER]
        t.add(name, cls, fmt_int(len(recs)), fmt_int(c["decomposition"]), fmt_int(c["greedy"]),
              fmt_int(c["solver"]), fmt_int(c["none"]), fmt_int(c["conflict-budget"]),
              fmt_time(median(fbt)), fmt_time(max((x for x in fbt if x is not None),
                                                  default=None)),
              fmt_pct(median(share)), fmt_int(median(lv)))
    tables.append(t)

    t = Table("e3_funnel", "E3. What each step of the fallback leaves (sums over the inputs)",
              ["family", "topologies", "inputs", "rules", "in cyclic components",
               "given to the solver", "conflicts", "conflicts, max of one input"],
              "Rules are the normalized A-B rules of the inputs; the decomposition leaves the "
              "rules that lie inside cyclic components; the greedy order and the lazy loop "
              "hand the solver only the rules that its candidate orders violate.")
    for name, cls, recs in groups:
        rules = sum(r.get("rules") or 0 for r in recs)
        comp = sum(r.get("fb_component_rules") or 0 for r in recs)
        solv = sum(r.get("fb_solver_rules") or 0 for r in recs)
        confl = [r.get("fb_conflicts") or 0 for r in recs]
        t.add(name, cls, fmt_int(len(recs)), fmt_int(rules), fmt_int(comp), fmt_int(solv),
              fmt_int(sum(confl)), fmt_int(max(confl)))
    tables.append(t)

    t = Table("e3_checks", "E3. Checks: Z3 on the paper's formula, and the concrete walks",
              ["family", "topologies", "inputs", "Z3 agrees", "Z3 over the cap",
               "Z3 time, median", "Z3 time, max", "CURSOR's orders walked",
               "configurations walked", "property checks", "violated", "Z3's orders walked",
               "violated, Z3's orders"],
              "Z3 gets the plain formula of `cursor synth --smt2` (one integer per update, one "
              "disjunction per rule) with 300 s and 12 GB; its time includes reading the file. "
              "The walk (`cursor-testkit`, example `walk`: test code that the tool does not "
              "link) builds every configuration along an order concretely and checks every "
              "property in it. It walks the order that CURSOR returns, and the order read from "
              "Z3's model (the updates by their position `x<i>`). Orders of more than 25,000 "
              "updates are not walked." + floor_note())
    for name, cls, recs in groups:
        z = [r["z3"] for r in recs if r.get("z3")]
        zs = [x["s"] for x in z if x["verdict"] in ("sat", "unsat")]
        w = [r["walk"] for r in recs if r.get("walk")]
        wz = [r["walk_z3"] for r in recs if r.get("walk_z3")]
        t.add(name, cls, fmt_int(len(recs)), fmt_int(sum(1 for x in z if x.get("agrees"))),
              fmt_int(sum(1 for x in z if x["verdict"] == "over-cap")), fmt_time(median(zs)),
              fmt_time(max(zs, default=None)), fmt_int(len(w)),
              fmt_int(sum(x.get("configurations", 0) for x in w)),
              fmt_int(sum(x.get("checks", 0) for x in w)),
              fmt_int(sum(x.get("violated", 0) for x in w)), fmt_int(len(wz)),
              fmt_int(sum(x.get("violated") or 0 for x in wz)
                      + sum(1 for x in wz if x.get("violated") is None)))
    tables.append(t)

    t = Table("e3_anatomy", "E3. Where the cycles come from",
              ["family", "inputs with an order", "every property alone acyclic",
               "some property alone cyclic", "no safe order", "conflicting rules, median",
               "property instances among them, median"],
              "For an input with an order, the rules of each property instance are checked on "
              "their own (from the rule list; no routing is recomputed): when each is acyclic, "
              "the cycle needs rules of several properties. For an input without a safe order, "
              "the conflicting rules are the minimal set that the fallback reports; their "
              "property instances are counted among the (at most 20) rules the message lists.")
    for fam, name in (("bgp", "BGP migrations"), ("igp", "IGP reweighting")):
        recs = [r for r in fb if r["family"] == fam]
        if not recs:
            continue
        withorder = [r for r in recs if r.get("anatomy")]
        between = sum(1 for r in withorder if r["anatomy"]["cyclic_properties"] == 0)
        none = [r for r in recs if r["outcome"] == "none" and r.get("conflict")]
        t.add(name, fmt_int(len(withorder)), fmt_int(between), fmt_int(len(withorder) - between),
              fmt_int(len(none)), fmt_int(median(r["conflict"]["rules"] for r in none)),
              fmt_int(median(r["conflict"]["listed_properties"] for r in none)))
    tables.append(t)
    return tables


# ---------------------------------------------------------------------------------------------
# E1: scaling


def per_input(rec, key):
    """Median over the repetitions of one input."""
    return median(x.get(key) for x in rec.get("reps", []))


def phase(rec, *keys):
    vals = []
    for x in rec.get("reps", []):
        ph = x.get("phases") or {}
        if all(k in ph for k in keys):
            vals.append(sum(ph[k] for k in keys))
    return median(vals)


def e1_tables(scale, igp_scale, smt, corpus):
    tables = []
    if scale:
        t = Table("e1_scale", "E1a. BGP migrations on ba:n:3, 4 threads",
                  ["scenario", "properties", "routers", "updates", "rules", "levels",
                   "engine", "engine, range over seeds", "whole run", "peak memory"],
                  "Medians over seeds 0-2 of the median of five runs per input; the range is "
                  "over the seeds. The engine is `cursor synth`'s synthesis (analysis, rules, "
                  "order, check); the whole run adds reading the instance and writing the "
                  "order.")
        four = [r for r in scale if r.get("threads") is None and r["outcome"] in ORDER]
        keys = sorted({(r["scenario"], r["props"], r["n"]) for r in four},
                      key=lambda k: (BGP_SCENARIOS.index(k[0]), PROPSETS.index(k[1]), k[2]))
        for sc, ps, n in keys:
            recs = [r for r in four if (r["scenario"], r["props"], r["n"]) == (sc, ps, n)]
            eng = [per_input(r, "engine_s") for r in recs]
            t.add(sc, PROP_NAMES[ps], fmt_int(n), fmt_int(median(r["updates"] for r in recs)),
                  fmt_int(median(r["rules"] for r in recs)),
                  fmt_int(median(r["levels"] for r in recs)), fmt_time(median(eng)),
                  fmt_range(min(eng), max(eng), fmt_time),
                  fmt_time(median(per_input(r, "wall_s") for r in recs)),
                  f"{median(per_input(r, 'rss_kb') for r in recs) / 1024:.0f} MB")
        tables.append(t)

        t = Table("e1_phases", "E1a. Where the time goes (fm2msrr, reachability, seed medians)",
                  ["routers", "updates", "read and parse", "build the model",
                   "slice and route graph", "symbolic execution and covers", "merge",
                   "normalize the rules", "levels", "check", "write", "whole run"],
                  "Phases of `cursor synth --stats`, medians over seeds and runs. The ordering "
                  "itself (levels and check) is what the stringent rules cost once the rules "
                  "exist.")
        for n in sorted({r["n"] for r in four}):
            recs = [r for r in four if r["scenario"] == "fm2msrr" and r["props"] == "reach"
                    and r["n"] == n]
            if not recs:
                continue
            t.add(fmt_int(n), fmt_int(median(r["updates"] for r in recs)),
                  fmt_time(median(phase(r, "time_read", "time_parse") for r in recs)),
                  fmt_time(median(phase(r, "time_lower") for r in recs)),
                  fmt_time(median(phase(r, "time_slice") for r in recs)),
                  fmt_time(median(phase(r, "time_run", "time_cover", "time_rerun")
                                  for r in recs)),
                  fmt_time(median(phase(r, "time_merge") for r in recs)),
                  fmt_time(median(phase(r, "time_normalize") for r in recs)),
                  fmt_time(median(phase(r, "time_levels") for r in recs)),
                  fmt_time(median(phase(r, "time_check") for r in recs)),
                  fmt_time(median(phase(r, "time_write") for r in recs)),
                  fmt_time(median(per_input(r, "wall_s") for r in recs)))
        tables.append(t)

        one = [r for r in scale if r.get("threads") == 1 and r["outcome"] in ORDER]
        if one:
            t = Table("e1_threads", "E1a. One thread against four",
                      ["scenario", "properties", "routers", "engine, 1 thread",
                       "engine, 4 threads"], "Medians over seeds 0-2 of five runs each.")
            for sc, ps, n in sorted({(r["scenario"], r["props"], r["n"]) for r in one},
                                    key=lambda k: (BGP_SCENARIOS.index(k[0]),
                                                   PROPSETS.index(k[1]))):
                a = [per_input(r, "engine_s") for r in one
                     if (r["scenario"], r["props"], r["n"]) == (sc, ps, n)]
                b = [per_input(r, "engine_s") for r in four
                     if (r["scenario"], r["props"], r["n"]) == (sc, ps, n)]
                t.add(sc, PROP_NAMES[ps], fmt_int(n), fmt_time(median(a)), fmt_time(median(b)))
            tables.append(t)

    if igp_scale:
        t = Table("e1_igp", "E1b. double-igp with one waypoint flow on ba:n:2",
                  ["routers", "updates", "inputs", "decided", "trivial (no rule)",
                   "engine, median", "engine, max", "rules, max"],
                  "Decided: an order or a proof that none exists. Times of decided inputs, "
                  "median of three runs each.")
        for n in sorted({r["n"] for r in igp_scale}):
            recs = [r for r in igp_scale if r["n"] == n]
            dec = [r for r in recs if r["outcome"] in ORDER + ["none"]]
            eng = [per_input(r, "engine_s") for r in dec]
            t.add(fmt_int(n), fmt_int(median(r.get("updates") for r in recs)),
                  fmt_int(len(recs)), fmt_int(len(dec)),
                  fmt_int(sum(1 for r in dec if not r.get("rules"))), fmt_time(median(eng)),
                  fmt_time(max(eng, default=None)),
                  fmt_int(max((r.get("rules") or 0 for r in dec), default=None)))
        tables.append(t)

    if corpus:
        zoo = [r for r in corpus if r["topo_class"] == "zoo" and r["outcome"] in ANALYSED]
        if zoo:
            t = Table("e1_zoo", "E1c. Engine time on the Topology Zoo (all nine scenarios)",
                      ["family", "scenario", "inputs", "updates, max", "engine, median",
                       "engine, 95th percentile", "engine, max", "under 10 ms", "under 100 ms"],
                      "Single runs of the corpus (E2), 4 threads; every input whose rule set "
                      "was derived and ordered, the fallback's included.")
            for fam, scs in (("BGP migrations", BGP_SCENARIOS),
                             ("IGP reweighting", IGP_SCENARIOS)):
                for sc in scs + [None]:
                    recs = [r for r in zoo if (sc is None and r["scenario"] in scs)
                            or r["scenario"] == sc]
                    eng = [r["engine_s"] for r in recs]
                    if not recs:
                        continue
                    t.add(fam, sc or "all", fmt_int(len(recs)),
                          fmt_int(max(r["updates"] for r in recs)), fmt_time(median(eng)),
                          fmt_time(quantile(eng, 0.95)), fmt_time(max(eng)),
                          fmt_pct(sum(1 for e in eng if e < 0.01) / len(eng)),
                          fmt_pct(sum(1 for e in eng if e < 0.1) / len(eng)))
            tables.append(t)

    if smt:
        t = Table("e1_smt", "E1d. The paper's plain SMT route against the stringent rules "
                  "(seed 0)",
                  ["scenario", "properties", "routers", "rules", "stringent ordering",
                   "whole engine", "Z3 on the same rules", "Z3 peak memory"],
                  "*Stringent ordering*: normalizing the rules, the levels and the check "
                  "(`--stats`, median of the five E1a runs of the same input). *Whole engine*: "
                  "the same runs, analysis included. Z3 gets the normalized rules of the same "
                  "run as SMT-LIB (`--smt2`) with 300 s and 12 GB; its time includes reading the "
                  "file. Once Z3 exceeds the cap, the larger sizes of that row are not run."
                  + floor_note())
        sc_index = {}
        for r in scale or []:
            if r.get("threads") is None and r["seed"] == 0:
                sc_index[(r["scenario"], r["props"], r["n"])] = r
        for r in sorted(smt, key=lambda r: (BGP_SCENARIOS.index(r["scenario"]),
                                            PROPSETS.index(r["props"]), r["n"])):
            z = r["z3"]
            base = sc_index.get((r["scenario"], r["props"], r["n"]))
            order = phase(base, "time_normalize", "time_levels", "time_check") if base else None
            eng = per_input(base, "engine_s") if base else None
            if z["verdict"] == "not-run":
                zt, zm = f"not run (over the cap at {z['over_cap_at']:,} routers)", ""
            elif z["verdict"] == "over-cap":
                zt, zm = "over 300 s", ""
            elif z["verdict"] == "failed":
                zt, zm = f"failed ({z.get('detail') or 'no answer'})"[:60], ""
            else:
                zt, zm = fmt_time(z["s"]), f"{z['rss_kb'] / 1024:.0f} MB"
            t.add(r["scenario"], PROP_NAMES[r["props"]], fmt_int(r["n"]),
                  fmt_int(r.get("rules")), fmt_time(order), fmt_time(eng), zt, zm)
        tables.append(t)
    return tables


Z3_FLOOR = None  # Z3's time on a trivial formula, set by main()


# ---------------------------------------------------------------------------------------------
# E4: the stringent rules against a solver alone


def fmt_secs(s):
    """Seconds, with a thousands separator from 100 s on."""
    return fmt_time(s) if s < 100 else f"{s:,.0f} s"


def fmt_us(s):
    """A short time in microseconds below a millisecond."""
    return f"{s * 1e6:.0f} µs" if s < 1e-3 else fmt_time(s)


def fmt_bytes(b):
    return f"{b / 1e3:,.0f} kB" if b < 1e6 else f"{b / 1e6:,.1f} MB"


def fmt_long_range(lo, hi):
    """Two long times in the unit that fmt_long picks for the larger."""
    for limit, div, unit in ((7200, 60, "min"), (2 * 86400, 3600, "h"),
                             (2 * 365.25 * 86400, 86400, "days")):
        if hi < limit:
            if hi < 120:
                return f"{fmt_time(lo)} – {fmt_time(hi)}"
            digits = 0 if unit == "min" and hi >= 600 else 1
            return f"{lo / div:.{digits}f} – {hi / div:.{digits}f} {unit}"
    return f"{lo / (365.25 * 86400):.1f} – {hi / (365.25 * 86400):.1f} years"


def fmt_long(s):
    """Seconds in the unit that keeps a long time readable: s, min, h, days, years."""
    if s is None:
        return ""
    if s < 120:
        return fmt_time(s)
    if s < 600:
        return f"{s / 60:.1f} min"
    if s < 7200:
        return f"{s / 60:.0f} min"
    if s < 2 * 86400:
        return f"{s / 3600:.1f} h"
    if s < 2 * 365.25 * 86400:
        return f"{s / 86400:.1f} days"
    return f"{s / (365.25 * 86400):.1f} years"


# Two-sided 95% quantiles of Student's t by degrees of freedom (larger: the next smaller key).
T95 = {1: 12.71, 2: 4.30, 3: 3.18, 4: 2.78, 5: 2.57, 6: 2.45, 7: 2.36, 8: 2.31, 9: 2.26,
       10: 2.23, 12: 2.18, 15: 2.13, 20: 2.09, 30: 2.04, 60: 2.00, 120: 1.98}


class PowerFit:
    """Least squares of log t on log x, t = a * x^b, with a 95% prediction interval."""

    def __init__(self, points):
        self.n = len(points)
        xs = [math.log(x) for x, _ in points]
        ys = [math.log(t) for _, t in points]
        self.mx = sum(xs) / self.n
        my = sum(ys) / self.n
        self.sxx = sum((x - self.mx) ** 2 for x in xs)
        self.b = sum((x - self.mx) * (y - my) for x, y in zip(xs, ys)) / self.sxx
        self.la = my - self.b * self.mx
        res = sum((y - self.la - self.b * x) ** 2 for x, y in zip(xs, ys))
        tot = sum((y - my) ** 2 for y in ys)
        self.r2 = 1 - res / tot if tot else 1.0
        dof = self.n - 2
        self.s = math.sqrt(res / dof) if dof > 0 else 0.0
        self.t = T95[max(k for k in T95 if k <= dof)] if dof > 0 else float("inf")

    def __call__(self, x):
        return math.exp(self.la + self.b * math.log(x))

    def interval(self, x):
        lx = math.log(x)
        half = self.t * self.s * math.sqrt(1 + 1 / self.n + (lx - self.mx) ** 2 / self.sxx)
        mid = self.la + self.b * lx
        return math.exp(mid - half), math.exp(mid + half)

    def reaches(self, t):
        """The x at which the fit reaches time t."""
        return math.exp((math.log(t) - self.la) / self.b)


FIT_FROM = 1.0  # seconds; solver times below this are dominated by fixed costs and not fitted


def ordering_s(phases):
    """Time of the ordering once the rules exist: levels (or the solver) and the check."""
    if not phases or "time_synth" not in phases:
        return None
    return phases["time_synth"] - phases.get("time_normalize", 0.0)


# The two runs of Z3 on the paper's formula: its default configuration (experiment heuristic)
# and its difference-logic solver (experiment heuristic-dl).
Z3_RUNS = {"z3": "Z3 alone, default", "dl": "Z3 alone, difference logic"}


def z3_cells(z):
    """One run of Z3 on an input: whether it finished (None: not run), its median time, the
    time it spent when it did not finish, its verdict and a few of its statistics."""
    z = z or {}
    done = z.get("finished")
    return {
        "state": done,
        "t": median(z.get("reps_s") or []) if done else None,
        "spent": z.get("s") if done is False else None,
        "verdict": z.get("verdict"),
        "detail": z.get("detail"),
        "smt2_bytes": z.get("smt2_bytes"),
        # Z3 leaves a counter out of its statistics while it is zero.
        "stats": {k: (z.get("stats") or {}).get(k, 0) for k in (
            "decisions", "conflicts", "arith-pivots", "max-memory")} if done else None,
    }


def z3_fit(rows, key):
    """The power fit of one Z3 run's finished times of at least FIT_FROM on the updates, two
    holdouts (fits without the largest finished point: on all the others and on the three
    smallest only, each asked for that point) and the largest finished row."""
    pts = [(w["updates"], w[key]["t"]) for w in rows if w[key]["t"] and w[key]["t"] >= FIT_FROM]
    hold = {}
    if len(pts) >= 4:
        for name, k in (("rest", len(pts) - 1), ("first3", 3)):
            f = PowerFit(pts[:k])
            hold[name] = {"fitted": k, "upto": pts[k - 1][0], "updates": pts[-1][0],
                          "measured": pts[-1][1], "predicted": f(pts[-1][0]),
                          "interval": f.interval(pts[-1][0]), "b": f.b}
    last = max((w for w in rows if w[key]["t"]), key=lambda w: w["updates"], default=None)
    return {"fit": PowerFit(pts) if len(pts) >= 3 else None, "points": pts, "holdout": hold,
            "last": last}


def e4_series(heur, dl=None):
    """Per scenario: rows in size order with the times of CURSOR, the built-in solver alone and
    the two runs of Z3 alone, and for each run of Z3 the power fit of its finished times."""
    dl_by_id = {r["id"]: r for r in dl or []}
    out = {}
    # The scenario of the paper's scalability experiment first.
    first = ["fm2msrr", "fm2scrr"]
    for sc in sorted({r["scenario"] for r in heur},
                     key=lambda sc: (first + BGP_SCENARIOS).index(sc)):
        rows = []
        for r in sorted((r for r in heur if r["scenario"] == sc), key=lambda r: r["n"]):
            if r.get("outcome") not in ORDER + ["none"]:
                continue
            so = r.get("solver_only") or {}
            rows.append({
                "n": r["n"], "updates": r["updates"], "rules": r["rules"],
                "levels": r["levels"],
                "engine": per_input(r, "engine_s"), "wall": per_input(r, "wall_s"),
                "rss_kb": per_input(r, "rss_kb"),
                "order": median(ordering_s(x.get("phases")) for x in r.get("reps", [])),
                "so_state": so.get("finished"), "so_conflicts": so.get("fb_conflicts"),
                "so_decisions": (so.get("fb_stats") or {}).get("decisions"),
                "so_engine": median(x.get("engine_s") for x in so.get("reps", [])),
                "so_order": median(ordering_s(x.get("phases")) for x in so.get("reps", [])),
                "so_wall": median(x.get("wall_s") for x in so.get("reps", [])),
                "so_rss_kb": median(x.get("rss_kb") for x in so.get("reps", [])),
                "z3": z3_cells(r.get("z3")),
                "dl": z3_cells((dl_by_id.get(r["id"]) or {}).get("z3")),
            })
        out[sc] = {"rows": rows, **{k: z3_fit(rows, k) for k in Z3_RUNS}}
    return out


def z3_failure(c, cap):
    """Why a run of Z3 gave no answer."""
    if c["verdict"] == "over-cap":
        return f"over {cap:.0f} s"
    if "out of memory" in (c["detail"] or ""):
        return "out of memory"
    return f"no answer ({c['verdict']})"


def z3_text(c, fit, last, w, cap):
    """The cell of one run of Z3 at row w: measured, over the cap, out of memory, or the fit's
    value beyond its largest finished size; and the ratio to CURSOR's whole run."""
    if c["t"] is not None:
        return fmt_time(c["t"]), f"{c['t'] / w['wall']:,.0f}×"
    if c["state"] is False and c["verdict"] == "over-cap":
        return f"over {cap:.0f} s", f"over {cap / w['wall']:,.0f}×"
    if c["state"] is False:
        return f"{z3_failure(c, cap)} after {fmt_time(c['spent'])}", ""
    if fit and last and w["updates"] > last["updates"]:
        t = fit(w["updates"])
        return f"projected {fmt_long(t)}", f"{t / w['wall']:,.0f}× (projected)"
    return "", ""


def e4_tables(heur, dl, cap):
    tables = []
    series = e4_series(heur, dl)
    for sc, ser in series.items():
        t = Table(f"e4_{sc}", f"E4. {sc} on ba:n:3: the stringent rules against a solver alone",
                  ["routers", "updates", "rules", "CURSOR: ordering", "CURSOR: whole run",
                   "built-in solver alone: ordering", "built-in solver alone: whole run",
                   "Z3 alone, default", "Z3 alone, difference logic",
                   "Z3 default / CURSOR whole run", "Z3 difference logic / CURSOR whole run"],
                  "Ordering: the time from the normalized rules to the checked order (the "
                  "stringent levels for CURSOR, the solver for the solver alone), both with the "
                  "final check. Whole run: the `cursor synth` process, reading the instance "
                  "included. Z3 alone: Z3 on the paper's plain formula of the same rules, "
                  "reading the formula included, without the analysis that derives the rules; "
                  "default: its default configuration; difference logic: "
                  "smt.auto_config=false smt.arith.solver=1. Each run of Z3 is capped at "
                  f"{cap:.0f} s and 12 GiB and not run at larger sizes after it first does not "
                  "finish; a value marked projected comes from the power fit of its finished "
                  "times of at least 1 s on the number of updates." + floor_note())
        for w in ser["rows"]:
            cells = {k: z3_text(w[k], ser[k]["fit"], ser[k]["last"], w, cap) for k in Z3_RUNS}
            if w["so_state"] is True:
                so_o, so_w = fmt_time(w["so_order"]), fmt_time(w["so_wall"])
            elif w["so_state"] is False:
                so_o, so_w = f"over {cap:.0f} s", ""
            else:
                so_o, so_w = "not run", ""
            t.add(fmt_int(w["n"]), fmt_int(w["updates"]), fmt_int(w["rules"]),
                  fmt_time(w["order"]), fmt_time(w["wall"]), so_o, so_w, cells["z3"][0],
                  cells["dl"][0], cells["z3"][1], cells["dl"][1])
        tables.append(t)
        for key, label in Z3_RUNS.items():
            fit, last = ser[key]["fit"], ser[key]["last"]
            if not fit or not any(w["updates"] > last["updates"] for w in ser["rows"]):
                continue
            note = (f"{label}. Fit: t = a·U^b on the {fit.n} finished runs of at least "
                    f"{FIT_FROM:.0f} s (U = updates), least squares on the logarithms: "
                    f"b = {fit.b:.2f}, R² = {fit.r2:.4f}; the fit reaches {cap:.0f} s at "
                    f"{fit.reaches(cap):,.0f} updates. Lower bound: the largest finished time "
                    f"scaled linearly in the updates ({fmt_time(last[key]['t'])} at "
                    f"{last['updates']:,} updates).")
            for h in ser[key]["holdout"].values():
                lo, hi = h["interval"]
                note += (f" Fitted on the {h['fitted']} smallest of those runs (up to "
                         f"{h['upto']:,} updates), the fit gives {fmt_secs(h['predicted'])} "
                         f"(95%: {fmt_secs(lo)} to {fmt_secs(hi)}) for the largest, "
                         f"{h['updates']:,} updates, which took {fmt_secs(h['measured'])}.")
            p = Table(f"e4_{sc}_projection" + ("" if key == "z3" else f"_{key}"),
                      f"E4. {sc}: {label}, projected beyond its largest finished size, "
                      "against CURSOR measured",
                      ["routers", "updates", "measured", "projected", "95% prediction interval",
                       "lower bound (linear)", "CURSOR: whole run", "CURSOR: engine",
                       "projected / CURSOR whole run"], note)
            for w in ser["rows"]:
                if w["updates"] <= last["updates"]:
                    continue
                c = w[key]
                lo, hi = fit.interval(w["updates"])
                measured = "not run" if c["state"] is None else z3_failure(c, cap)
                p.add(fmt_int(w["n"]), fmt_int(w["updates"]), measured,
                      fmt_long(fit(w["updates"])), fmt_long_range(lo, hi),
                      fmt_long(last[key]["t"] * w["updates"] / last["updates"]),
                      fmt_time(w["wall"]), fmt_time(w["engine"]),
                      f"{fit(w['updates']) / w['wall']:,.0f}×")
            tables.append(p)
    c = Table("e4_counters", "E4. What the solvers did where Z3 finished",
              ["scenario", "routers", "rules", "built-in solver alone: decisions",
               "built-in solver alone: conflicts", "Z3", "Z3: decisions", "Z3: conflicts",
               "Z3: simplex pivots", "Z3: time per decision", "Z3: peak memory", "formula"],
              "Decisions, conflicts and pivots as the solvers count them (Z3: `-st`). Z3's time "
              "per decision is its whole time over its decisions; its peak memory is its own "
              "statistic; the formula is the size of the SMT-LIB file.")
    for sc, ser in series.items():
        for w in ser["rows"]:
            for key, label in Z3_RUNS.items():
                zs = w[key]["stats"]
                if not zs:
                    continue
                c.add(sc, fmt_int(w["n"]), fmt_int(w["rules"]), fmt_int(w["so_decisions"]),
                      fmt_int(w["so_conflicts"]), label.removeprefix("Z3 alone, "),
                      fmt_int(zs["decisions"]), fmt_int(zs["conflicts"]),
                      fmt_int(zs["arith-pivots"]),
                      fmt_us(w[key]["t"] / zs["decisions"]) if zs["decisions"] else "",
                      fmt_bytes(zs["max-memory"] * 2**20),  # Z3 counts MiB
                      fmt_bytes(w[key]["smt2_bytes"]))
    tables.append(c)
    return tables


def floor_note():
    return (f" Z3 takes {fmt_time(Z3_FLOOR)} on a trivial formula (starting the process), so "
            "that much of every Z3 time is a floor." if Z3_FLOOR else "")


def z3_floor(results):
    """Z3's median time on a trivial formula (eval.py smt), or None."""
    path = results / "z3-floor.json"
    return json.loads(path.read_text())["median_s"] if path.exists() else None


def heuristic_cap(results):
    """The solver cap of the E4 run: the time of its first run that did not finish, else the
    harness default."""
    recs = load(results, "heuristic") or []
    over = [r["z3"]["s"] for r in recs if (r.get("z3") or {}).get("finished") is False
            and r["z3"].get("verdict") == "over-cap"]
    return round(min(over)) if over else 600.0


def main():
    global Z3_FLOOR
    results = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "eval" / "results"
    Z3_FLOOR = z3_floor(results)
    corpus = load(results, "corpus")
    fb = load(results, "fallback")
    scale = load(results, "scale")
    igp_scale = load(results, "igp-scale")
    smt = load(results, "smt")
    heur = load(results, "heuristic")
    heur_dl = load(results, "heuristic-dl")
    tables = []
    if corpus:
        tables += e2_tables(corpus)
    if fb:
        tables += e3_tables(fb)
    tables += e1_tables(scale, igp_scale, smt, corpus)
    if heur:
        tables += e4_tables(heur, heur_dl, heuristic_cap(results))
    for t in tables:
        t.write()
        print(t.markdown())


if __name__ == "__main__":
    main()
