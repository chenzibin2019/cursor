# fallback-compare

The SMT fallback against the graph-based fallback, on every corpus input whose stringent rules
are cyclic.

Written by `python3 eval/fallback_compare.py report` from `eval/results/fallback-compare.jsonl(.gz)`; the environment of the run is `eval/results/env-fallback-compare.json`.

2834 inputs; verdicts agree on 2834, deterministic on 2834; fallback time in all: SMT 6.8 s, graph-based 78.1 s
noise (same code, 2571 inputs): speedup median 1.000, 5th to 95th percentile 0.706 to 1.396

| What the SMT fallback needed (corpus run) | Inputs | SMT: median | Max | Total | Graph-based: median | Max | Total | Graph-based faster | Within noise | Slower |
|---|---|---|---|---|---|---|---|---|---|---|
| Decomposition | 1,920 | 0.078 ms | 82.9 ms | 2.6 s | 0.076 ms | 75.7 ms | 2.6 s | 96 | 1,716 | 108 |
| First greedy order | 651 | 0.219 ms | 367 ms | 2.4 s | 0.221 ms | 573 ms | 2.7 s | 17 | 613 | 21 |
| Exact search (CDCL solver) | 63 | 0.998 ms | 212 ms | 1.3 s | 1.16 ms | 30.5 s | 70.1 s | 11 | 26 | 26 |
| No safe order (proof) | 200 | 0.255 ms | 61.2 ms | 439 ms | 0.098 ms | 675 ms | 2.8 s | 114 | 55 | 31 |
| All | 2,834 | 0.113 ms | 367 ms | 6.8 s | 0.105 ms | 30.5 s | 78.1 s | 238 | 2,410 | 186 |

Faster or slower: the speedup (SMT time / graph-based time) outside 0.71 to 1.42, the spread of the inputs on which both run the same code.

| Settled under the graph-based fallback | Inputs | Graph-based faster | Within noise | Slower | Speedup: median | Geometric mean | Min | Max | SMT total | Graph-based total |
|---|---|---|---|---|---|---|---|---|---|---|
| Learning | 61 | 11 | 26 | 24 | 0.85 | 0.58 | 0.0075 | 2.40 | 956 ms | 18.2 s |
| Hand-over to the solver | 2 | 0 | 0 | 2 | 0.01 | 0.01 | 0.0043 | 0.01 | 305 ms | 51.9 s |
| No safe order | 200 | 114 | 55 | 31 | 1.55 | 1.41 | 0.0071 | 18.68 | 439 ms | 2.8 s |
| All that reach a search | 263 | 125 | 81 | 57 | 1.37 | 1.10 | 0.0043 | 18.68 | 1.7 s | 72.8 s |

| Fallback time | under 1 ms | 1 to 10 ms | 10 to 100 ms | 0.1 to 1 s | 1 to 10 s | over 10 s |
|---|---|---|---|---|---|---|
| SMT | 2,308 | 388 | 131 | 7 | 0 | 0 |
| Graph-based | 2,308 | 376 | 128 | 17 | 2 | 3 |

| Slowest inputs (either fallback) | Settled (SMT / graph-based) | Updates | Rules | SMT | Graph-based | Speedup | Dead ends | Synthesis, SMT | Graph-based |
|---|---|---|---|---|---|---|---|---|---|
| `double-igp/ba:50:2/flows-50/s13` | solver / solver | 97 | 79,288 | 212 ms | 30.5 s | 0.00697 | 1000 | 9.1 s | 39.2 s |
| `halve-igp/zoo:Ntelos/flows-20/s0` | solver / solver | 58 | 53,074 | 93.0 ms | 21.4 s | 0.00435 | 1000 | 1.8 s | 22.9 s |
| `double-igp/zoo:Geant2012/flows-20/s0` | solver / learn | 61 | 46,024 | 97.5 ms | 10.9 s | 0.00895 | 352 | 1.7 s | 13.1 s |
| `double-igp/ba:50:2/flows-50/s14` | solver / learn | 97 | 8,020 | 11.8 ms | 1.6 s | 0.0075 | 612 | 654 ms | 2.1 s |
| `double-igp/ba:50:2/flows-50/s12` | solver / learn | 97 | 68,824 | 113 ms | 1.5 s | 0.0762 | 39 | 36.1 s | 36.5 s |
| `double-igp/zoo:Ntelos/flows-20/s0` | solver / learn | 58 | 53,074 | 83.7 ms | 945 ms | 0.0886 | 37 | 1.3 s | 2.3 s |
| `halve-igp/zoo:Quest/flows-20/s0` | none / none | 31 | 1,466 | 6.38 ms | 675 ms | 0.00945 | 484 | 32.0 ms | 698 ms |
| `halve-igp/zoo:Geant2012/flows-20/s0` | solver / learn | 61 | 46,024 | 88.1 ms | 652 ms | 0.135 | 17 | 1.5 s | 2.8 s |
| `double-igp/ba:50:2/flows-50/s3` | solver / learn | 97 | 24,054 | 30.0 ms | 633 ms | 0.0475 | 62 | 748 ms | 1.4 s |
| `halve-igp/zoo:GtsPoland/flows-20/s2` | solver / learn | 37 | 36,317 | 52.7 ms | 611 ms | 0.0863 | 28 | 1.9 s | 2.9 s |
| `double-igp/zoo:UsSignal/flows-20/s1` | greedy / greedy | 78 | 85,909 | 268 ms | 573 ms | 0.468 | 0 | 42.3 s | 46.8 s |
| `double-igp/zoo:Funet/flows-20/s0` | none / none | 30 | 9,280 | 22.0 ms | 558 ms | 0.0393 | 267 | 275 ms | 814 ms |

## Columns of fallback-compare.csv

Times are in milliseconds. `smt` is `--fallback-search solver`, `graph` is `--fallback-search learn`.

| Column | Meaning |
|---|---|
| `id` | input id: <scenario>/<topology>/<properties or flows-F>/s<seed>, as in the corpus run |
| `family` | bgp or igp |
| `scenario` | cursor gen scenario |
| `props` | property set (flows: IGP waypoint flows; waypoint-eq9: --primary-prefix --waypoints-only) |
| `topology` | cursor gen --topology |
| `topo_class` | abilene, power-law (ba:n:m) or zoo (Topology Zoo) |
| `topo_name` | topology name |
| `flows` | IGP: waypoint flows (--flows) |
| `seed` | generator seed |
| `routers` | routers of the instance |
| `links` | links |
| `updates` | updates to order |
| `rules` | A-B rules after normalization |
| `corpus_outcome` | what settled the input in the corpus run (its fallback was the SMT one): decomposition, greedy (first greedy order), solver (the exact search) or none (no safe order) |
| `group` | the figure's group: same (corpus_outcome decomposition or greedy: both fallbacks run the same code), order (an order found by the search), none (no safe order) |
| `smt_outcome` | outcome with --fallback-search solver |
| `graph_outcome` | outcome with --fallback-search learn: decomposition, greedy, learn (order after learning), solver (a component handed to the solver after 1,000 dead ends) or none |
| `verdicts_agree` | both give an order, or both prove that none exists |
| `deterministic` | the SMT fallback's outcome is the corpus run's, and every round gives its search's outcome |
| `same_order` | both orders are the same sequence (empty: no order) |
| `rounds` | timed rounds (3; 1 when a run of the first round took over 10 s) |
| `smt_fallback_ms` | fallback time with --fallback-search solver, ms, median over the rounds (cursor synth --summary) |
| `graph_fallback_ms` | fallback time with --fallback-search learn, ms, median |
| `speedup` | smt_fallback_ms / graph_fallback_ms: over 1, the graph-based fallback is faster |
| `smt_fallback_ms_r1..r3` | fallback time of each round (round 1 and 3: SMT first; round 2: graph-based first) |
| `graph_fallback_ms_r1..r3` | the same for the graph-based fallback |
| `smt_synth_ms, graph_synth_ms` | synthesis time (analysis, rules, order, check), ms, median |
| `smt_synth_ms_r1..r3, graph_synth_ms_r1..r3` | synthesis time of each round |
| `smt_wall_ms, graph_wall_ms` | wall time of the cursor synth process, ms, median |
| `component_updates, component_rules` | updates and rules of the cyclic components left after the decomposition |
| `smt_solver_rules, smt_solver_rounds, smt_conflicts` | rules given to the CDCL solver, its rounds and conflicts |
| `smt_graphs, graph_graphs` | dependency graphs explored before the order or the proof, the stringent graph included |
| `graph_dead_ends, graph_learnt_rules, graph_handoffs` | dead ends of the graph-based search, rules it learnt, components handed to the solver |
| `smt_conflict_rules, graph_conflict_rules` | no safe order: rules in the minimal conflicting set that each reports |
