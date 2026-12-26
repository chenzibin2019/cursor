#!/usr/bin/env python3
"""Flat CSV files of the raw results of eval/eval.py, for plotting elsewhere. Standard library only.

Usage: python3 eval/export.py [RESULTS_DIR] [OUT_DIR]

Reads <experiment>.jsonl (or .jsonl.gz) from RESULTS_DIR (default eval/results) and writes to
OUT_DIR (default eval/export):

- <experiment>.csv       one row per input: the instance, the outcome, the counts, and the times
                         (for repeated runs their median, min and max)
- <experiment>_runs.csv  one row per timed run, for the experiments that repeat runs
- corpus_end_to_end.csv  every corpus input once, end to end with the corpus run's limits raised:
                         its corpus-learn row, or its corpus-unlimited row when the corpus run
                         did not decide it (the exp column says which)
- README.md              what every column means
- cursor-eval-results.zip  all of the above, the raw JSON Lines (gzipped) and the environment
                         files of the runs

Nothing is computed that the raw records do not hold, except the medians, minima and maxima
over repeated runs and, in smt.csv, CURSOR's times joined from scale.jsonl (same input, seed 0).
"""

import csv
import gzip
import json
import statistics
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EXPERIMENTS = ["corpus", "corpus-learn", "corpus-unlimited", "fallback", "learn", "scale",
               "igp-scale", "smt"]

INPUT_COLUMNS = [
    ("id", "input id: <scenario>/<topology>/<properties or flows-F>/s<seed>[/t1]"),
    ("exp", "experiment"),
    ("family", "bgp (BGP migrations) or igp (IGP reweighting)"),
    ("scenario", "cursor gen scenario"),
    ("props", "property set: reach, reach+waypoint (--primary-prefix), waypoint-eq9 "
              "(--primary-prefix --waypoints-only), waypoint-egress (the same, read with "
              "synth --egress-waypoints), flows (IGP: waypoint flows)"),
    ("topology", "topology as passed to cursor gen --topology"),
    ("topo_class", "abilene, power-law (ba:n:m) or zoo (Topology Zoo)"),
    ("topo_name", "topology name (zoo:<file> for the Topology Zoo)"),
    ("seed", "generator seed"),
    ("flows", "IGP: number of waypoint flows (--flows); empty for BGP"),
    ("n", "scaling experiments: the n of ba:n:m"),
    ("threads", "worker threads when not the default (4)"),
    ("gen_flags", "extra flags of cursor gen"),
    ("synth_flags", "extra flags of cursor synth"),
    ("routers", "routers of the generated instance (cursor gen's summary)"),
    ("links", "links"),
    ("sessions", "iBGP sessions"),
    ("updates", "updates (the n of the order)"),
    ("property_entries", "property entries of the instance"),
    ("reflectors", "route reflectors"),
    ("egresses", "egress routers"),
    ("gen_s", "seconds of cursor gen (process wall time)"),
]

RESULT_COLUMNS = [
    ("outcome", "stringent: the stringent rules are acyclic and give the order; decomposition, "
                "greedy, solver: the step of the fallback that settled the A-B rules (learn.csv, "
                "corpus_learn.csv: the learn search's, with learn when it needed a dead end, and "
                "solver after a hand-over); none: no "
                "safe order exists (exit 5); conflict-budget: the fallback's conflict budget; "
                "cube-budget, node-budget: a budget of the analysis (exit 1); time-cap: over the "
                "time limit (60 s per corpus input; corpus_unlimited.csv: still running at the "
                "limit of its pass, cap_s, and not yet run in the next); memory-cap "
                "(corpus_unlimited.csv): stopped at the resident-memory limit, 12.5 GiB (13 GiB "
                "until 18 December 2026, 05:00 UTC), or ended by the kernel's OOM killer first "
                "(oom_kill); signal: died of a signal it was not sent; "
                "unsafe-end: the end configuration is unsafe (exit 3); n/a: cursor gen cannot "
                "build the input; error: anything else"),
    ("code", "exit code of cursor synth (empty when stopped at the time or memory limit)"),
    ("rules", "normalized A-B rules (summary line)"),
    ("levels", "levels of the order"),
    ("engine_s", "seconds of synthesize: analysis, rules, order and check (summary line)"),
    ("wall_s", "seconds of the cursor synth process: also reading the input and writing the "
               "order"),
    ("rss_kb", "peak resident memory of the cursor synth process, KiB"),
    ("fallback", "what settled the rules when the stringent rules are cyclic (summary line)"),
    ("fb_s", "seconds of the fallback"),
    ("fb_rule_updates", "updates named by the rules that the fallback received"),
    ("fb_component_updates", "updates inside cyclic components after the decomposition"),
    ("fb_component_rules", "rules inside cyclic components after the decomposition"),
    ("fb_solver_updates", "updates of the components handed to the solver"),
    ("fb_solver_rules", "rules handed to the solver"),
    ("fb_conflicts", "conflicts of the solver"),
    ("corpus_outcome", "learn.csv, corpus_learn.csv, corpus_unlimited.csv, "
                       "corpus_end_to_end.csv: the outcome of the same input in corpus.csv"),
    ("graphs", "corpus_learn.csv, corpus_unlimited.csv, corpus_end_to_end.csv: dependency graphs "
               "explored before the order or the proof that there is none, the stringent graph "
               "included (1: the stringent rules give the order); empty when the analysis gave "
               "no rules"),
    ("first_outcome, first_wall_s", "corpus_learn.csv: for an input the corpus run decided that "
                                    "went over the time limit of the rerun and ran again with "
                                    "the safety cap (600 s), the first attempt's outcome and "
                                    "wall time"),
    ("cap_s", "corpus_unlimited.csv, corpus_end_to_end.csv: the time limit of the run, seconds "
              "(600 in the first pass, 3600 in the second and last; empty: none, the first runs "
              "before the passes); a run that finished within it is the same as one without"),
    ("tasks_at_stop", "corpus_unlimited.csv: for a run stopped at the time or memory limit, its "
                      "threads then (1: past the analysis's thread pool, normalizing the rules "
                      "or in the fallback)"),
    ("oom_kill", "corpus_unlimited.csv, corpus_end_to_end.csv: for memory-cap, true when the "
                 "kernel's OOM killer ended the run, its memory growing faster than the "
                 "watchdog looks, when the container's 13.35 GiB for the harness and its runs "
                 "ran out (its threads then as the watchdog last saw them, no stack sample)"),
    ("phase_at_stop", "corpus_unlimited.csv, corpus_end_to_end.csv: for a run stopped at the "
                      "time or memory limit, where it was: analysis (more than one thread), "
                      "and past it, by a stack sample, normalize (removing the rules that "
                      "shorter rules imply), levels (Kahn's algorithm on the stringent rules), "
                      "fallback (the exact search on the A-B rules), check or other; empty "
                      "when there is no sample"),
    ("attempt1_*, attempt2_*", "corpus_unlimited.csv, corpus_end_to_end.csv: the earlier "
                               "attempts of an input that ran again, in order: over the node "
                               "budget or the memory, again on one thread with 2^28 nodes; "
                               "still running at the limit of its pass, again from the start "
                               "with the next limit (600 s, then 3600 s). Each with "
                               "its outcome, wall_s, rss_kb, threads, cap_s, tasks_at_stop, "
                               "phase_at_stop and oom_kill"),
    ("same_order", "learn.csv: both searches of the fallback returned the same sequence"),
]

PREFIXES = [
    ("time_*", "phase times of cursor synth --stats, seconds: read, parse, lower (build the "
               "model), slice (rmg: the route graph, part of slice), run (symbolic execution), "
               "cover, rerun, merge, synth (normalize + levels + check, the fallback included), "
               "normalize, levels, check, synthesize (the whole engine), write"),
    ("cnt_*", "counters of cursor synth --stats (BDD nodes, cubes, clauses, labels, ...)"),
    ("fbs_*", "the fallback's own statistics from --stats (components, passes, conflicts, "
              "decisions, graphs explored, ...)"),
    ("learn_*, solver_*", "learn.csv: the run under cursor synth --fallback-search learn and "
                          "under --fallback-search solver, each with the columns above under "
                          "its prefix (learn_engine_s, solver_fbs_conflicts, ...); *_search_* "
                          "(corpus_learn.csv: search_*): "
                          "the search line of --summary: graphs explored before the order or "
                          "the proof, decomposed, candidates, hand-overs, dead ends, learnt "
                          "rules, the updates of their one_of and before_last_of sides, proof "
                          "rules, solver rounds"),
    ("conflict_*", "for outcome none: the rules of the minimal conflicting set (rules), whether "
                   "the message calls them minimal, how many it lists (at most 20), the "
                   "property instances among the listed ones, and how many it does not list"),
    ("z3_*", "{z3} on the plain formula of cursor synth --smt2 (one integer per update, one "
             "disjunction per rule), 300 s and 12 GB: verdict (sat, unsat, over-cap, failed, "
             "not-run), s (wall time, reading the file included), rss_kb, smt2_bytes, agrees "
             "(fallback.csv: Z3's verdict is CURSOR's), over_cap_at (smt.csv: routers at which "
             "this configuration first exceeded the cap; larger sizes are not run)"),
    ("walk_*", "the concrete walk of CURSOR's order (cursor-testkit example walk, test code): "
               "ok, configurations, checks (property checks), violated, s"),
    ("walk_z3_*", "the same walk of the order read from Z3's model"),
    ("walk_reversed_*", "the control: CURSOR's order walked backwards (violations expected)"),
    ("anatomy_*", "for an input with cyclic stringent rules and an order: property instances "
                  "with rules (properties), those whose own stringent rules are cyclic "
                  "(cyclic_properties), and whether the union is acyclic (always false)"),
    ("*_median, *_min, *_max", "over the repeated runs of an input (reps: their number)"),
    ("cursor_order_s, cursor_engine_s, cursor_wall_s", "smt.csv: CURSOR on the same input "
     "(scale.jsonl, seed 0, medians of its runs): normalize + levels + check, the engine, the "
     "process"),
]

DICT_PREFIX = {"phases": "", "counters": "cnt_", "fb_stats": "fbs_", "conflict": "conflict_",
               "search": "search_", "z3": "z3_", "walk": "walk_", "walk_z3": "walk_z3_",
               "walk_reversed": "walk_reversed_", "anatomy": "anatomy_"}


def load(results, name):
    for suffix, opener in ((".jsonl", open), (".jsonl.gz", gzip.open)):
        path = results / f"{name}{suffix}"
        if path.exists():
            with opener(path, "rt") as f:
                return [json.loads(line) for line in f if line.strip()]
    return None


def scalar(v):
    if isinstance(v, list):
        return " ".join(map(str, v))
    if isinstance(v, bool):
        return "true" if v else "false"
    return "" if v is None else v


def summarize(values):
    vals = [v for v in values if isinstance(v, (int, float)) and not isinstance(v, bool)]
    if not vals:
        return None, None, None
    return statistics.median(vals), min(vals), max(vals)


def flatten(rec):
    row = {}
    for k, v in rec.items():
        if k == "reps":
            continue
        if k == "attempts":
            # corpus-unlimited: the earlier attempts of the input, in order.
            for n, a in enumerate(v, 1):
                for k2, v2 in a.items():
                    row[f"attempt{n}_{k2}"] = scalar(v2)
        elif isinstance(v, dict) and rec.get("exp") == "learn" and k in ("learn", "solver"):
            # The two runs of one input: each run's fields under its prefix.
            for k2, v2 in flatten(v).items():
                row[f"{k}_{k2}"] = v2
        elif isinstance(v, dict):
            pre = DICT_PREFIX.get(k, k + "_")
            for k2, v2 in v.items():
                if not isinstance(v2, (dict, list)):
                    row[pre + k2] = scalar(v2)
        else:
            row[k] = scalar(v)
    reps = rec.get("reps")
    if reps:
        row["reps"] = len(reps)
        keys = sorted({k for r in reps for k, v in r.items() if not isinstance(v, (dict, list))})
        for k in keys:
            med, lo, hi = summarize(r.get(k) for r in reps)
            row[f"{k}_median"], row[f"{k}_min"], row[f"{k}_max"] = (scalar(med), scalar(lo),
                                                                   scalar(hi))
        phase_keys = sorted({k for r in reps for k in (r.get("phases") or {})})
        for k in phase_keys:
            med, _, _ = summarize((r.get("phases") or {}).get(k) for r in reps)
            row[f"{k}_median"] = scalar(med)
    return row


def runs_rows(rec):
    for i, r in enumerate(rec.get("reps") or []):
        row = {"id": rec["id"], "run": i}
        for k, v in r.items():
            if isinstance(v, dict):
                for k2, v2 in v.items():
                    row[k2] = scalar(v2)
            else:
                row[k] = scalar(v)
        yield row


def ordered(columns):
    known = [c for c, _ in INPUT_COLUMNS + RESULT_COLUMNS]
    first = [c for c in known if c in columns]
    return first + sorted(c for c in columns if c not in first)


def write_csv(path, rows):
    cols = ordered({c for r in rows for c in r})
    with open(path, "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=cols, extrasaction="ignore", lineterminator="\n")
        w.writeheader()
        w.writerows(rows)
    return cols


def smt_join(smt_rows, scale):
    base = {}
    for r in scale or []:
        if r.get("threads") is None and r.get("seed") == 0:
            base[(r["scenario"], r["props"], r["n"])] = r
    for row in smt_rows:
        b = base.get((row["scenario"], row["props"], row["n"]))
        if not b:
            continue
        reps = b.get("reps") or []
        order = [sum((x.get("phases") or {}).get(k, 0) for k in
                     ("time_normalize", "time_levels", "time_check"))
                 for x in reps if x.get("phases")]
        row["cursor_order_s"] = scalar(summarize(order)[0])
        row["cursor_engine_s"] = scalar(summarize(x.get("engine_s") for x in reps)[0])
        row["cursor_wall_s"] = scalar(summarize(x.get("wall_s") for x in reps)[0])


def z3_version(results):
    for p in sorted(results.glob("env-*.json")):
        try:
            v = json.loads(p.read_text()).get("z3")
        except (OSError, ValueError):
            continue
        if v:
            return v.replace("Z3 version ", "Z3 ").replace(" - 64 bit", "")
    return "Z3"


def readme(written, z3):
    out = ["# Raw results of the evaluation, as CSV", "",
           "Written by `eval/export.py` from the JSON Lines of `eval/eval.py` "
           "(`eval/results/*.jsonl.gz`, which hold every field). `docs/evaluation.md` describes "
           "the experiments. Times are seconds, memory KiB. An empty cell is a value the run "
           "did not produce (for example the phase times of a run that failed).", "",
           "| File | Rows |", "|---|---|"]
    out += [f"| `{name}` | {rows:,} |" for name, rows in written]
    out += ["", "## Columns", "", "| Column | Meaning |", "|---|---|"]
    out += [f"| `{c}` | {d} |" for c, d in INPUT_COLUMNS + RESULT_COLUMNS]
    out += [f"| `{c}` | {d.replace('{z3}', z3)} |" for c, d in PREFIXES]
    out += ["", "`*_runs.csv` has one row per timed run of an input (`run` counts from 0) with "
            "its engine and process times, peak memory, and (scale, igp-scale) its phase "
            "times.", ""]
    return "\n".join(out)


def main():
    results = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "eval" / "results"
    out = Path(sys.argv[2]) if len(sys.argv) > 2 else ROOT / "eval" / "export"
    out.mkdir(parents=True, exist_ok=True)
    written = []
    scale = load(results, "scale")
    for name in EXPERIMENTS:
        recs = load(results, name)
        if not recs:
            continue
        rows = [flatten(r) for r in recs]
        if name == "smt":
            smt_join(rows, scale)
        stem = name.replace("-", "_")
        write_csv(out / f"{stem}.csv", rows)
        written.append((f"{stem}.csv", len(rows)))
        runs = [row for r in recs for row in runs_rows(r)]
        if runs:
            write_csv(out / f"{stem}_runs.csv", runs)
            written.append((f"{stem}_runs.csv", len(runs)))
    # Every corpus input once, end to end: the inputs the corpus run did not decide take their
    # run with its limits raised.
    learned, unlimited = load(results, "corpus-learn"), load(results, "corpus-unlimited")
    if learned and unlimited:
        by_id = {r["id"]: r for r in learned}
        by_id.update({r["id"]: r for r in unlimited})
        rows = [flatten(r) for r in by_id.values()]
        write_csv(out / "corpus_end_to_end.csv", rows)
        written.append(("corpus_end_to_end.csv", len(rows)))
    (out / "README.md").write_text(readme(written, z3_version(results)))
    archive = out / "cursor-eval-results.zip"
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as z:
        for name, _ in written:
            z.write(out / name, f"csv/{name}")
        z.write(out / "README.md", "csv/README.md")
        for p in sorted(results.glob("*.jsonl.gz")) + sorted(results.glob("*.json")):
            z.write(p, f"raw/{p.name}")
        for p in sorted(results.glob("*.jsonl")):
            if not (results / f"{p.name}.gz").exists():
                with open(p, "rb") as f:
                    z.writestr(f"raw/{p.name}.gz", gzip.compress(f.read(), 9))
    for name, rows in written:
        print(f"{out / name}: {rows:,} rows")
    print(f"{archive}: {archive.stat().st_size / 2**20:.1f} MiB")


if __name__ == "__main__":
    main()
