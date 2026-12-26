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

ORDER = ["stringent", "decomposition", "greedy", "learn", "solver"]
CYCLIC = ["decomposition", "greedy", "learn", "solver", "none", "conflict-budget"]
ANALYSED = ORDER + ["none"]
NOT_ANALYSED = ["cube-budget", "node-budget", "time-cap", "memory-cap", "signal", "error"]
SAFETY_CAP = 600.0  # seconds: eval.py's limit for a run that has no other (corpus-learn's retry)
CORPUS_CAP = 60.0  # seconds per corpus input (eval.py)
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
        "solver_rate": (c["solver"] + c["none"]) / len(analysed)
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
# The learn search against the solver search (eval.py learn)

# (outcome of the learn search, row label)
LEARN_ROWS = [("decomposition", "order: decomposition"), ("greedy", "order: greedy order"),
              ("learn", "order: learning"), ("solver", "order: solver (hand-over)"),
              ("none", "no safe order (proof)")]
GRAPH_BINS = [("2", 2, 2), ("3", 3, 3), ("4", 4, 4), ("5–10", 5, 10), ("11–100", 11, 100),
              ("> 100", 101, math.inf)]


def search_of(rec, s):
    return rec[s].get("search") or {}


# Graphs explored per input over the whole corpus: the stringent graph alone, then more.
CORPUS_GRAPH_BINS = [("1 graph (stringent rules)", 1, 1), ("2", 2, 2), ("3", 3, 3), ("4", 4, 4),
                     ("5", 5, 5), ("6–10", 6, 10), ("11–100", 11, 100),
                     ("101–1,000", 101, 1000), ("over 1,000", 1001, math.inf)]
CORPUS_OUTCOME_ROWS = [("stringent", "order: stringent rules"),
                       ("decomposition", "order: decomposition"),
                       ("greedy", "order: first greedy order"), ("learn", "order: learning"),
                       ("solver", "order: solver (hand-over)"), ("none", "no safe order (proof)")]


def corpus_learn_tables(recs, corpus):
    """The corpus again under the learn search: dependency graphs explored per input, and the
    synthesis time."""
    tables = []
    rerun = {r["id"] for r in recs}
    # Inputs that hit a budget or the time limit in the corpus run never reach the fallback;
    # they were run again only with eval.py corpus-learn --undecided.
    carried = [r for r in corpus if r["outcome"] in NOT_ANALYSED and r["id"] not in rerun]
    not_analysed = carried + [r for r in recs if r["outcome"] in NOT_ANALYSED
                              and r["corpus_outcome"] in NOT_ANALYSED]
    # Inputs the corpus run decided that the rerun has not reached (a partial run).
    missing = [r for r in corpus if r["outcome"] not in NOT_ANALYSED and r["id"] not in rerun]
    decided = [r for r in recs if r["outcome"] not in NOT_ANALYSED]
    # Decided by the corpus run and still over the limit after the second attempt with the
    # safety cap (eval.py corpus-learn).
    over = [r for r in recs if r["outcome"] in NOT_ANALYSED
            and r["corpus_outcome"] not in NOT_ANALYSED]
    again = [r for r in recs if r.get("first_outcome")]
    extra = [("over the time limit (rerun)", over), ("not run yet", missing)]
    extra = [(h, rs) for h, rs in extra if rs]
    header = ["inputs", "not analysed (budget or time limit)"] + [h for h, _ in extra] + [
        b for b, _, _ in CORPUS_GRAPH_BINS]

    def cells(rs, keep=lambda r: True):
        gs = [r.get("graphs") for r in rs if keep(r)]
        others = [[r for r in xs if keep(r)] for xs in [not_analysed] + [x for _, x in extra]]
        return [fmt_int(len(gs) + sum(map(len, others)))] + [fmt_int(len(x)) for x in others] + [
            fmt_int(sum(1 for g in gs if g is not None and lo <= g <= hi))
            for _, lo, hi in CORPUS_GRAPH_BINS]

    note = ("Graphs: the stringent graph; when it is cyclic, the decomposed graph if the "
            "decomposition settled a rule, then one candidate order of all updates per pass of "
            "Kahn's loop on the A-B rules (the first, then one per dead end that is not the "
            "proof), and the solver's rounds after a hand-over. An input whose stringent rules "
            "give the order explores 1 graph. *Not analysed*: the analysis hit a budget or the "
            "time limit before there were rules; such an input never reaches the fallback.")
    if carried:
        note += (f" {len(carried):,} of them are the corpus run's outcomes, not run again.")
    if again:
        note += (f" {len(again):,} input{'s' if len(again) > 1 else ''} went over the time limit "
                 "of the rerun, on a slower machine than the corpus run's, and ran once more with "
                 f"the safety cap of {SAFETY_CAP:g} s.")
    t = Table("corpus_graphs",
              "Dependency graphs explored per input, every corpus input, learn search",
              ["family"] + header, note)
    fams = [("BGP", "bgp", None), ("IGP", "igp", None)] + [
        (f"IGP, {f} flow{'s' if f > 1 else ''}", "igp", f)
        for f in sorted({r["flows"] for r in corpus if r["family"] == "igp"})]
    # Per family and flow count, with no row blended across the families.
    for label, fam, flows in fams:
        def keep(r):
            return r["family"] == fam and (flows is None or r["flows"] == flows)
        t.add(label, *cells(decided, keep))
    tables.append(t)

    t = Table("corpus_graphs_outcome",
              "Dependency graphs explored per input, by what settled it (learn search, every "
              "corpus input the analysis decided)",
              ["outcome", "inputs"] + [b for b, _, _ in CORPUS_GRAPH_BINS],
              "The same graphs as above; rows by the step that gave the order, or the proof that "
              "there is none.")

    def bins(rs):
        gs = [r.get("graphs") for r in rs]
        return [fmt_int(len(rs))] + [
            fmt_int(sum(1 for g in gs if g is not None and lo <= g <= hi))
            for _, lo, hi in CORPUS_GRAPH_BINS]

    for fam, flab in (("bgp", "BGP"), ("igp", "IGP")):
        for o, label in CORPUS_OUTCOME_ROWS:
            g = [r for r in decided if r["family"] == fam and r["outcome"] == o]
            if g:
                t.add(f"{flab}, {label}", *bins(g))
    tables.append(t)

    rerun_undecided = [r for r in recs if r["corpus_outcome"] in NOT_ANALYSED]
    if rerun_undecided:
        reasons = [("cube-budget", "cube budget"), ("node-budget", "node budget"),
                   ("time-cap", "time limit")]
        pending = any(r["outcome"] in NOT_ANALYSED and r["id"] not in rerun for r in corpus)
        note = ("Both runs with the same budgets and a limit of 60 s per input, on different "
                "machines (the rerun's is the slower). *Decided*: the analysis gave rules, and "
                "the input counts in the tables above with its graphs.")
        base = {r["id"]: r for r in corpus}
        budgets = ("cube-budget", "node-budget")
        same = [r["wall_s"] / base[r["id"]]["wall_s"] for r in rerun_undecided
                if r["outcome"] == r["corpus_outcome"] and r["outcome"] in budgets]
        if same:
            note += (f" The {len(same):,} inputs that hit the same budget in both runs take a "
                     f"median of {statistics.median(same):.2f} times as long in the rerun.")
        late = [r["wall_s"] for r in corpus if r["outcome"] in budgets and r["wall_s"] > CORPUS_CAP]
        if late:
            note += (f" The corpus run recorded {len(late):,} of its budget outcomes after more "
                     f"than {CORPUS_CAP:g} s (up to {max(late):.1f} s), past its limit.")
        t = Table("corpus_learn_undecided",
                  "Inputs the corpus run did not decide, run again (learn search)",
                  ["corpus run", "inputs"] + [f"rerun: {lab}" for _, lab in reasons]
                  + ["rerun: decided"] + (["not run yet"] if pending else []), note)
        for fam, flab in (("bgp", "BGP"), ("igp", "IGP")):
            for o, lab in reasons:
                cs = [r for r in corpus if r["family"] == fam and r["outcome"] == o]
                if not cs:
                    continue
                ids = {r["id"] for r in cs}
                rs = [r for r in recs if r["id"] in ids]
                t.add(f"{flab}, {lab}", fmt_int(len(cs)),
                      *[fmt_int(sum(1 for r in rs if r["outcome"] == o2)) for o2, _ in reasons],
                      fmt_int(sum(1 for r in rs if r["outcome"] not in NOT_ANALYSED)),
                      *([fmt_int(len(cs) - len(rs))] if pending else []))
        tables.append(t)

    t = Table("corpus_graphs_exact", "Inputs by the exact number of graphs explored",
              ["graphs", "BGP", "IGP"])
    for v in sorted({r.get("graphs") for r in decided if r.get("graphs") is not None}):
        b = sum(1 for r in decided if r["family"] == "bgp" and r.get("graphs") == v)
        i = sum(1 for r in decided if r["family"] == "igp" and r.get("graphs") == v)
        t.add(fmt_int(v), fmt_int(b), fmt_int(i))
    tables.append(t)

    base = {r["id"]: r for r in corpus}
    t = Table("corpus_learn_time",
              "Synthesis time of every input the analysis decided, learn search (rerun)",
              ["family", "inputs", "median", "90th percentile", "max", "over 1 s", "over 10 s",
               "over 60 s", "fallback time, total", "time against the corpus run, median"],
              "Synthesis time: `cursor synth`'s engine time (analysis, rules, order and check), "
              "one run per input. *Time against the corpus run*: the ratio of the two engine "
              "times of the same input, over the inputs that took at least 10 ms in both runs. "
              "On inputs whose stringent rules give the order no fallback code runs, so their "
              "ratio is the machine's alone.")
    rows = [("BGP", lambda r: r["family"] == "bgp"),
            ("IGP, stringent rules acyclic", lambda r: r["family"] == "igp"
             and r["outcome"] == "stringent"),
            ("IGP, stringent rules cyclic (the fallback ran)", lambda r: r["family"] == "igp"
             and r["outcome"] != "stringent")]
    for label, keep in rows:
        rs = [r for r in decided if keep(r) and r.get("engine_s") is not None]
        if not rs:
            continue
        e = [r["engine_s"] for r in rs]
        fb = [r.get("fb_s") for r in rs if r.get("fb_s") is not None]
        ratio = [r["engine_s"] / base[r["id"]]["engine_s"] for r in rs
                 if r["engine_s"] >= 0.01 and (base.get(r["id"], {}).get("engine_s") or 0) >= 0.01]
        t.add(label, fmt_int(len(rs)), fmt_time(median(e)), fmt_time(quantile(e, 0.9)),
              fmt_time(max(e)), fmt_int(sum(1 for x in e if x > 1)),
              fmt_int(sum(1 for x in e if x > 10)), fmt_int(sum(1 for x in e if x > 60)),
              fmt_time(sum(fb)) if fb else "",
              f"{median(ratio):.2f}x" if ratio else "")
    tables.append(t)
    return tables


def end_to_end(learned, unlimited):
    """Every corpus input once: its corpus-learn record, or its corpus-unlimited record when the
    corpus run did not decide it and it ran again with the limits raised."""
    by_id = {r["id"]: r for r in learned}
    by_id.update({r["id"]: r for r in unlimited})
    return list(by_id.values())


def corpus_unlimited_tables(learned, unlimited, corpus):
    """The corpus end to end: the inputs that the corpus run did not decide, run again with its
    limits raised (eval.py corpus-unlimited), with every other input as corpus-learn ran it."""
    tables = []
    ran = {r["id"] for r in unlimited}
    pending = [r for r in corpus if r["outcome"] in NOT_ANALYSED and r["id"] not in ran]
    groups = [("order: stringent rules", ["stringent"]),
              ("order: fallback", ["decomposition", "greedy", "learn", "solver"]),
              ("no safe order", ["none"]), ("node budget", ["node-budget"]),
              ("memory", ["memory-cap"]),
              ("still running at the time limit", ["time-cap"]),
              ("other", ["signal", "error", "cube-budget"])]
    groups = [(h, os) for h, os in groups if h.startswith(("order", "no safe"))
              or any(r["outcome"] in os for r in unlimited)]

    def tried(r, outcomes):
        return any(a.get("outcome") in outcomes for a in r.get("attempts") or [])

    def span(s):
        return f"{s / 3600:g} h" if s >= 3600 else f"{s / 60:g} min"

    one_thread = [r for r in unlimited if tried(r, ("node-budget", "memory-cap", "signal"))]
    uncapped = [r for r in unlimited if tried(r, ("time-cap",))]
    first = min((a["cap_s"] for r in unlimited for a in r.get("attempts") or []
                 if a.get("cap_s")), default=None)
    later = sorted({r["cap_s"] for r in uncapped if r.get("cap_s")})
    note = ("No cube or conflict limit, the node budget at 2^27 on the default threads "
            "(*node budget*); a run stops at 12.5 GiB of resident memory (*memory*; 13 GiB "
            "until 18 December 2026, 05:00 UTC), or the kernel's OOM killer ends it first when "
            "the container's 13.35 GiB run out.")
    if first and later:
        note += (f" Every input had {span(first)} in a first pass; those still running then "
                 f"ran again from the start with {', then '.join(span(c) for c in later)}, "
                 "and the run ended after that pass.")
    note += " *Time*: engine time of the inputs with an order or a proof."
    for rs, what in ((one_thread, "over the node budget or the memory in the first pass ran "
                                  "again on one thread with 2^28 nodes"),
                     (uncapped, f"still running at {span(first or 0)} ran again with "
                                f"{', then '.join(span(c) for c in later)}")):
        if rs:
            done = sum(1 for r in rs if r["outcome"] in ANALYSED)
            note += (f" {len(rs):,} input{'s' if len(rs) > 1 else ''} {what}; {done:,} of them "
                     "then finished.")
    left = [r for r in uncapped if r["outcome"] in ("node-budget", "memory-cap", "signal")
            and r.get("threads") != 1]
    if left:
        note += (f" {len(left):,} of those that ran again with a longer limit stopped at the "
                 "node budget or the memory on the default threads and did not run again on one "
                 "thread.")
    t = Table("corpus_unlimited",
              "Inputs the corpus run did not decide, again with its limits raised (learn search)",
              ["corpus run", "inputs"] + [h for h, _ in groups]
              + (["not run yet"] if pending else []) + ["time, median", "time, max"], note)
    for fam, flab in (("bgp", "BGP"), ("igp", "IGP")):
        for o, lab in (("cube-budget", "cube budget"), ("node-budget", "node budget"),
                       ("time-cap", "time limit")):
            cs = {r["id"] for r in corpus if r["family"] == fam and r["outcome"] == o}
            if not cs:
                continue
            rs = [r for r in unlimited if r["id"] in cs]
            e = [r["engine_s"] for r in rs if r["outcome"] in ANALYSED and r.get("engine_s")]
            t.add(f"{flab}, {lab}", fmt_int(len(cs)),
                  *[fmt_int(sum(1 for r in rs if r["outcome"] in os)) for _, os in groups],
                  *([fmt_int(len(cs) - len(rs))] if pending else []),
                  fmt_time(median(e)), fmt_time(max(e) if e else None))
    tables.append(t)

    # Where the time of the inputs that now finish goes, and where the others stopped.
    done = [r for r in unlimited if r["outcome"] in ANALYSED and r.get("phases")]
    if done:
        t = Table("corpus_unlimited_phases",
                  "Where the time goes with the corpus run's limits raised, on the inputs it "
                  "did not decide that now finish",
                  ["family", "inputs", "rules out of the analysis: median", "max",
                   "analysis: median", "max", "normalizing the rules: median", "max",
                   "fallback: median", "max", "share of the time normalizing the rules"],
                  "Phase times of cursor synth --stats: the analysis (symbolic execution, then "
                  "merging its clauses), normalizing the rules (removing every rule that a "
                  "shorter one implies), and the fallback. The share is over the summed engine "
                  "times.")
        # The harness reads phase times only from a run with an order (exit code 0).
        bare = [r for r in unlimited if r["outcome"] in ANALYSED and not r.get("phases")]
        if bare:
            how = " with no safe order" if all(r["outcome"] == "none" for r in bare) else ""
            t.note += (f" Left out: {len(bare)} input{'s' if len(bare) > 1 else ''} that now "
                       f"finish{how}, without phase times.")
        for fam, flab in (("bgp", "BGP"), ("igp", "IGP")):
            rs = [r for r in done if r["family"] == fam]
            if not rs:
                continue
            ph = lambda r, *ks: sum((r["phases"].get(k) or 0) for k in ks)
            raw = [(r.get("counters") or {}).get("clauses_raw") for r in rs]
            raw = [x for x in raw if x is not None]
            run = [ph(r, "time_run", "time_rerun", "time_cover", "time_merge") for r in rs]
            nm = [ph(r, "time_normalize") for r in rs]
            fb = [r.get("fb_s") or 0 for r in rs]
            total = sum(r.get("engine_s") or 0 for r in rs)
            t.add(flab, fmt_int(len(rs)), fmt_int(median(raw)),
                  fmt_int(max(raw) if raw else None), fmt_time(median(run)), fmt_time(max(run)),
                  fmt_time(median(nm)), fmt_time(max(nm)), fmt_time(median(fb)),
                  fmt_time(max(fb)), f"{100 * sum(nm) / total:.0f}%" if total else "")
        tables.append(t)
    stopped = [r for r in unlimited if r["outcome"] in ("time-cap", "node-budget", "memory-cap")]
    if stopped:
        phases = [("analysis", "analysis"), ("normalize", "normalizing the rules"),
                  ("fallback", "fallback search")]
        t = Table("corpus_unlimited_stops",
                  "Where the inputs that have not finished stopped, by their last limit",
                  ["last limit", "inputs"] + [lab for _, lab in phases] + ["other or unknown"],
                  "*Analysis*: more than one thread left (the analysis runs on a thread pool "
                  "that cursor synth drops afterwards); past it, a stack sample by gdb at the "
                  "stop. *Node budget*: in the analysis, whose tasks hold the BDDs. *Unknown*: "
                  "stopped before the harness took samples.")
        def limit(r):
            """The limit a run stopped at, as a sort key with its label: the time limit of its
            pass, the node budget or the memory."""
            if r["outcome"] == "node-budget":
                return (1, 0, "node budget")
            if r["outcome"] == "memory-cap":
                return (1, 1, "memory")
            c = r.get("cap_s") or 0
            return (0, c, f"{c / 3600:g} h" if c >= 3600 else f"{c / 60:g} min")

        def where(r):
            if r["outcome"] == "node-budget":
                return "analysis"
            return r.get("phase_at_stop") or (
                "analysis" if r.get("tasks_at_stop") not in (None, 1) else None)

        for key in sorted({limit(r) for r in stopped}):
            rs = [r for r in stopped if limit(r) == key]
            t.add(key[2], fmt_int(len(rs)),
                  *[fmt_int(sum(1 for r in rs if where(r) == ph)) for ph, _ in phases],
                  fmt_int(sum(1 for r in rs if where(r) not in {ph for ph, _ in phases})))
        tables.append(t)

    merged = end_to_end(learned, unlimited)
    waiting = {r["id"] for r in pending}
    # Still running at the time limit of the last pass.
    later = {r["id"] for r in unlimited if r["outcome"] == "time-cap"}
    t = Table("corpus_unlimited_graphs",
              "Dependency graphs explored per input, every corpus input end to end, with the "
              "corpus run's limits raised (learn search)",
              ["family", "inputs", "not analysed"] + (["not run yet"] if pending else [])
              + (["still running at the time limit"] if later else [])
              + [b for b, _, _ in CORPUS_GRAPH_BINS],
              "The inputs the corpus run decided as corpus-learn ran them (none hit a limit "
              "there), the others with the limits raised. *Not analysed*: the analysis "
              "stopped at the node budget or the memory stop.")
    fams = [("BGP", "bgp", None), ("IGP", "igp", None)] + [
        (f"IGP, {f} flow{'s' if f > 1 else ''}", "igp", f)
        for f in sorted({r["flows"] for r in corpus if r["family"] == "igp"})]
    for label, fam, flows in fams:
        rs = [r for r in merged
              if r["family"] == fam and (flows is None or r["flows"] == flows)]
        gs = [r.get("graphs") for r in rs if r["outcome"] in ANALYSED]
        t.add(label, fmt_int(len(rs)),
              fmt_int(sum(1 for r in rs if r["outcome"] not in ANALYSED
                          and r["id"] not in waiting and r["id"] not in later)),
              *([fmt_int(sum(1 for r in rs if r["id"] in waiting))] if pending else []),
              *([fmt_int(sum(1 for r in rs if r["id"] in later))] if later else []),
              *[fmt_int(sum(1 for g in gs if g is not None and lo <= g <= hi))
                for _, lo, hi in CORPUS_GRAPH_BINS])
    tables.append(t)

    t = Table("corpus_unlimited_time",
              "Synthesis time of every corpus input end to end, with the corpus run's limits "
              "raised (learn search)",
              ["family", "inputs", "median", "90th percentile", "max", "over 60 s", "over 10 min",
               "over 1 h"],
              "Engine time of every input with an order or a proof that there is none; the "
              "inputs the corpus run decided as corpus-learn ran them.")
    rows = [("BGP", lambda r: r["family"] == "bgp"),
            ("IGP, stringent rules acyclic", lambda r: r["family"] == "igp"
             and r["outcome"] == "stringent"),
            ("IGP, stringent rules cyclic (the fallback ran)", lambda r: r["family"] == "igp"
             and r["outcome"] != "stringent")]
    for label, keep in rows:
        e = [r["engine_s"] for r in merged
             if r["outcome"] in ANALYSED and r.get("engine_s") is not None and keep(r)]
        if e:
            t.add(label, fmt_int(len(e)), fmt_time(median(e)), fmt_time(quantile(e, 0.9)),
                  fmt_time(max(e)), fmt_int(sum(1 for x in e if x > 60)),
                  fmt_int(sum(1 for x in e if x > 600)), fmt_int(sum(1 for x in e if x > 3600)))
    tables.append(t)
    return tables


def learn_tables(recs):
    tables = []
    groups = [(label, [r for r in recs if r["outcome"] == o]) for o, label in LEARN_ROWS]
    groups = [(label, g) for label, g in groups if g] + [("all", recs)]

    def graphs(r, s="learn"):
        return search_of(r, s).get("graphs")

    top = sorted(recs, key=lambda r: (-(graphs(r) or 0), r["id"]))[:5]
    t = Table("learn_graphs",
              "Dependency graphs explored before the order (or before the proof that there is "
              "none), learn search, on every input with cyclic stringent rules",
              ["outcome", "inputs"] + [f"{b} graphs" for b, _, _ in GRAPH_BINS]
              + ["median", "max", "solver search: median", "solver search: max"],
              "Graphs: the stringent graph (cyclic on every one of these inputs), the decomposed "
              "graph when the decomposition settled a rule, then one candidate order of all "
              "updates per pass of Kahn's loop on the A-B rules (the first, then one per dead "
              "end that is not the proof). Under the solver search each solver round that "
              "returns an order is a candidate instead of a dead end. Most graphs: "
              + "; ".join(f"`{r['id']}` ({graphs(r)}, solver search {graphs(r, 'solver')})"
                          for r in top) + ".")
    for label, g in groups:
        gs = [graphs(r) for r in g]
        t.add(label, fmt_int(len(g)),
              *[fmt_int(sum(1 for x in gs if x is not None and lo <= x <= hi))
                for _, lo, hi in GRAPH_BINS],
              fmt_int(median(gs)), fmt_int(max((x for x in gs if x is not None), default=None)),
              fmt_int(median(graphs(r, "solver") for r in g)),
              fmt_int(max((graphs(r, "solver") or 0 for r in g), default=None)))
    tables.append(t)

    t = Table("learn_work", "The learn search against the solver search, on the same inputs",
              ["outcome", "inputs", "same verdict", "same order", "hand-overs",
               "dead ends: median", "max", "learnt rules: max", "solver search conflicts: median",
               "max", "fallback time: median", "max", "solver search: median", "max",
               "orders walked", "violated"],
              "The outcome is the learn search's; the solver search ran on the same generated "
              "input, right after it, and gave the corpus run's verdict on every input. *Same "
              "order*: the two searches returned the same sequence. Fallback times are "
              "`cursor synth`'s own measurement of the fallback (`--summary`), one run each. An "
              "order of the learn search that differs from the solver search's is walked "
              "concretely (every configuration along it, every property checked).")
    for label, g in groups:
        def ok(r):
            return (r["learn"]["outcome"] in ORDER) == (r["solver"]["outcome"] in ORDER)
        de = [search_of(r, "learn").get("dead_ends") for r in g]
        lr = [search_of(r, "learn").get("learnt_rules") for r in g]
        cf = [r["solver"].get("fb_conflicts") for r in g]
        tl = [r["learn"].get("fb_s") for r in g]
        ts = [r["solver"].get("fb_s") for r in g]
        w = [r["walk"] for r in g if r.get("walk")]
        with_order = [r for r in g if "same_order" in r]
        t.add(label, fmt_int(len(g)), fmt_int(sum(1 for r in g if ok(r))),
              fmt_int(sum(1 for r in with_order if r["same_order"])) if with_order else "",
              fmt_int(sum(search_of(r, "learn").get("handoffs") or 0 for r in g)),
              fmt_int(median(de)), fmt_int(max((x or 0 for x in de), default=None)),
              fmt_int(max((x or 0 for x in lr), default=None)),
              fmt_int(median(cf)), fmt_int(max((x or 0 for x in cf), default=None)),
              fmt_time(median(tl)), fmt_time(max((x for x in tl if x is not None), default=None)),
              fmt_time(median(ts)), fmt_time(max((x for x in ts if x is not None), default=None)),
              fmt_int(len(w)), fmt_int(sum(x.get("violated") or 0 for x in w)))
    tables.append(t)

    none = [r for r in recs if r["outcome"] == "none"]
    if none:
        t = Table("learn_proofs", "Proofs that no safe order exists: learn search and solver "
                  "search",
                  ["inputs", "learnt rules: median", "max", "rules behind the proof: median",
                   "max", "after shrinking: median", "max", "minimal",
                   "solver search, after shrinking: median", "max", "minimal", "smaller",
                   "same size", "larger"],
                  "*Rules behind the proof*: the original rules that the learn search's proof "
                  "rests on (the blockers of the last knot, learnt rules replaced by the rules "
                  "they were learnt from). Both searches then shrink their set by deletion; "
                  "*smaller*, *same size* and *larger* compare the learn search's shrunk set "
                  "with the solver search's.")
        pr = [search_of(r, "learn").get("proof_rules") for r in none]
        lr = [search_of(r, "learn").get("learnt_rules") for r in none]
        cl = [(r["learn"].get("conflict") or {}).get("rules") for r in none]
        cs = [(r["solver"].get("conflict") or {}).get("rules") for r in none]
        pairs = [(a, b) for a, b in zip(cl, cs) if a is not None and b is not None]
        t.add(fmt_int(len(none)), fmt_int(median(lr)), fmt_int(max(x or 0 for x in lr)),
              fmt_int(median(pr)), fmt_int(max(x or 0 for x in pr)), fmt_int(median(cl)),
              fmt_int(max((x for x in cl if x is not None), default=None)),
              fmt_int(sum(1 for r in none if (r["learn"].get("conflict") or {}).get("minimal"))),
              fmt_int(median(cs)), fmt_int(max((x for x in cs if x is not None), default=None)),
              fmt_int(sum(1 for r in none
                          if (r["solver"].get("conflict") or {}).get("minimal"))),
              fmt_int(sum(1 for a, b in pairs if a < b)),
              fmt_int(sum(1 for a, b in pairs if a == b)),
              fmt_int(sum(1 for a, b in pairs if a > b)))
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


def floor_note():
    return (f" Z3 takes {fmt_time(Z3_FLOOR)} on a trivial formula (starting the process), so "
            "that much of every Z3 time is a floor." if Z3_FLOOR else "")


def z3_floor(results):
    """Z3's median time on a trivial formula (eval.py smt), or None."""
    path = results / "z3-floor.json"
    return json.loads(path.read_text())["median_s"] if path.exists() else None


def main():
    global Z3_FLOOR
    results = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "eval" / "results"
    Z3_FLOOR = z3_floor(results)
    corpus = load(results, "corpus")
    fb = load(results, "fallback")
    scale = load(results, "scale")
    igp_scale = load(results, "igp-scale")
    smt = load(results, "smt")
    learn = load(results, "learn")
    corpus_learn = load(results, "corpus-learn")
    corpus_unlimited = load(results, "corpus-unlimited")
    tables = []
    if corpus:
        tables += e2_tables(corpus)
    if fb:
        tables += e3_tables(fb)
    if learn:
        tables += learn_tables(learn)
    if corpus_learn and corpus:
        tables += corpus_learn_tables(corpus_learn, corpus)
    if corpus_unlimited and corpus_learn and corpus:
        tables += corpus_unlimited_tables(corpus_learn, corpus_unlimited, corpus)
    tables += e1_tables(scale, igp_scale, smt, corpus)
    for t in tables:
        t.write()
        print(t.markdown())


if __name__ == "__main__":
    main()
