# fallback-compare

The SMT fallback against the graph-based fallback, on every corpus input whose stringent rules
are cyclic.

Written by `python3 eval/fallback_compare.py report` from `eval/results/fallback-compare.jsonl(.gz)`; the environment of the run is `eval/results/env-fallback-compare.json`.

2834 inputs; verdicts agree on 2834, deterministic on 2834; fallback time in all: SMT 2.3 s, graph-based 2.0 s
noise (same code, 2571 inputs): speedup median 1.000, 5th to 95th percentile 0.700 to 1.454

| What the SMT fallback needed (corpus run) | Inputs | SMT: median | Max | Total | Graph-based: median | Max | Total | Graph-based faster | Within noise | Slower |
|---|---|---|---|---|---|---|---|---|---|---|
| Decomposition | 1,920 | 0.046 ms | 35.8 ms | 1.1 s | 0.045 ms | 43.3 ms | 1.2 s | 108 | 1,725 | 87 |
| First greedy order | 651 | 0.092 ms | 28.8 ms | 509 ms | 0.094 ms | 25.5 ms | 503 ms | 21 | 613 | 17 |
| Exact search (CDCL solver) | 63 | 0.537 ms | 60.5 ms | 450 ms | 0.398 ms | 25.7 ms | 218 ms | 31 | 31 | 1 |
| No safe order (proof) | 200 | 0.211 ms | 34.3 ms | 252 ms | 0.102 ms | 11.6 ms | 137 ms | 98 | 101 | 1 |
| All | 2,834 | 0.062 ms | 60.5 ms | 2.3 s | 0.059 ms | 43.3 ms | 2.0 s | 258 | 2,470 | 106 |

Faster or slower: the speedup (SMT time / graph-based time) outside 0.69 to 1.45, the spread of the inputs on which both run the same code.

| Settled under the graph-based fallback | Inputs | Graph-based faster | Within noise | Slower | Speedup: median | Geometric mean | Min | Max | SMT total | Graph-based total |
|---|---|---|---|---|---|---|---|---|---|---|
| Learning | 63 | 31 | 31 | 1 | 1.44 | 1.49 | 0.6141 | 3.83 | 450 ms | 218 ms |
| No safe order | 200 | 98 | 101 | 1 | 1.44 | 1.70 | 0.5526 | 12.93 | 252 ms | 137 ms |
| All that reach a search | 263 | 129 | 132 | 2 | 1.44 | 1.64 | 0.5526 | 12.93 | 702 ms | 355 ms |

| Rules in the cyclic components | Inputs | SMT: median | Total | Graph-based: median | Total | Graph-based / SMT, totals | Speedup: median | Graph-based faster | Within noise | Slower |
|---|---|---|---|---|---|---|---|---|---|---|
| Under 1,000 | 209 | 0.158 ms | 138 ms | 0.093 ms | 63.4 ms | 0.46 | 1.39 | 101 | 106 | 2 |
| 1,000 to 9,999 | 36 | 2.85 ms | 148 ms | 1.70 ms | 90.6 ms | 0.61 | 1.42 | 17 | 19 | 0 |
| 10,000 to 49,999 | 14 | 11.7 ms | 245 ms | 8.37 ms | 113 ms | 0.46 | 1.58 | 8 | 6 | 0 |
| 50,000 or more | 4 | 43.6 ms | 172 ms | 22.2 ms | 88.0 ms | 0.51 | 1.85 | 3 | 1 | 0 |

| Fallback time | under 1 ms | 1 to 10 ms | 10 to 100 ms | 0.1 to 1 s | 1 to 10 s | over 10 s |
|---|---|---|---|---|---|---|
| SMT | 2,497 | 282 | 55 | 0 | 0 | 0 |
| Graph-based | 2,512 | 274 | 48 | 0 | 0 | 0 |

| Slowest inputs (either fallback) | Settled (SMT / graph-based) | Updates | Rules | SMT | Graph-based | Speedup | Dead ends | Synthesis, SMT | Graph-based |
|---|---|---|---|---|---|---|---|---|---|
| `double-igp/ba:50:2/flows-50/s13` | solver / learn | 97 | 79,288 | 60.5 ms | 23.3 ms | 2.59 | 46 | 12.1 s | 10.5 s |
| `halve-igp/zoo:Ntelos/flows-20/s0` | solver / learn | 58 | 53,074 | 54.1 ms | 14.1 ms | 3.83 | 296 | 1.6 s | 1.4 s |
| `halve-igp/ba:50:2/flows-50/s13` | solver / learn | 97 | 79,288 | 52.2 ms | 25.7 ms | 2.03 | 259 | 10.5 s | 8.9 s |
| `halve-igp/zoo:Oteglobe/flows-3/s0` | decomposition / decomposition | 99 | 150,390 | 23.3 ms | 43.3 ms | 0.537 | 0 | 12.1 s | 12.6 s |
| `double-igp/zoo:Ntelos/flows-20/s0` | solver / learn | 58 | 53,074 | 37.5 ms | 12.2 ms | 3.07 | 87 | 1.2 s | 1.5 s |
| `halve-igp/zoo:Oteglobe/flows-5/s0` | decomposition / decomposition | 99 | 150,562 | 26.5 ms | 35.9 ms | 0.738 | 0 | 13.9 s | 13.7 s |
| `double-igp/zoo:Oteglobe/flows-3/s0` | decomposition / decomposition | 99 | 150,390 | 35.8 ms | 35.7 ms | 1 | 0 | 13.5 s | 12.8 s |
| `double-igp/zoo:Geant2012/flows-20/s0` | solver / learn | 61 | 46,024 | 35.5 ms | 14.3 ms | 2.48 | 211 | 1.7 s | 1.8 s |
| `double-igp/ba:50:2/flows-50/s12` | solver / learn | 97 | 68,824 | 35.0 ms | 21.0 ms | 1.67 | 79 | 35.5 s | 35.1 s |
| `double-igp/zoo:Ans/flows-20/s1` | none / none | 25 | 762 | 34.3 ms | 6.88 ms | 4.99 | 176 | 48.9 ms | 20.2 ms |
| `double-igp/zoo:Oteglobe/flows-10/s0` | decomposition / decomposition | 99 | 155,170 | 30.1 ms | 33.9 ms | 0.889 | 0 | 14.0 s | 13.8 s |
| `halve-igp/zoo:Oteglobe/flows-10/s0` | decomposition / decomposition | 99 | 155,170 | 29.3 ms | 31.9 ms | 0.92 | 0 | 12.3 s | 13.4 s |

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
| `graph_learn_rounds, graph_mirrored` | full orders of the graph-based search that broke a rule not active yet, and components on which it also ran its mirrored direction |
| `smt_conflict_rules, graph_conflict_rules` | no safe order: rules in the minimal conflicting set that each reports |
