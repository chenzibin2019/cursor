# fallback-compare

The SMT fallback against the graph-based fallback, on every corpus input whose stringent rules
are cyclic.

Written by `python3 eval/fallback_compare.py report` from `eval/results/fallback-compare.jsonl(.gz)`; the environment of the run is `eval/results/env-fallback-compare.json`.

2834 inputs; verdicts agree on 2834, deterministic on 2834; fallback time in all: SMT 2.0 s, graph-based 1.7 s
noise (same code, 2571 inputs): speedup median 1.000, 5th to 95th percentile 0.693 to 1.428

| What the SMT fallback needed (corpus run) | Inputs | SMT: median | Max | Total | Graph-based: median | Max | Total | Graph-based faster | Within noise | Slower |
|---|---|---|---|---|---|---|---|---|---|---|
| Decomposition | 1,920 | 0.049 ms | 27.9 ms | 906 ms | 0.048 ms | 29.2 ms | 903 ms | 98 | 1,729 | 93 |
| First greedy order | 651 | 0.090 ms | 18.8 ms | 419 ms | 0.091 ms | 26.0 ms | 435 ms | 22 | 593 | 36 |
| Exact search (CDCL solver) | 63 | 0.506 ms | 53.2 ms | 426 ms | 0.382 ms | 21.7 ms | 194 ms | 28 | 35 | 0 |
| No safe order (proof) | 200 | 0.206 ms | 31.0 ms | 242 ms | 0.106 ms | 9.30 ms | 130 ms | 91 | 105 | 4 |
| All | 2,834 | 0.064 ms | 53.2 ms | 2.0 s | 0.062 ms | 29.2 ms | 1.7 s | 239 | 2,462 | 133 |

Faster or slower: the speedup (SMT time / graph-based time) outside 0.69 to 1.44, the spread of the inputs on which both run the same code.

| Settled under the graph-based fallback | Inputs | Graph-based faster | Within noise | Slower | Speedup: median | Geometric mean | Min | Max | SMT total | Graph-based total |
|---|---|---|---|---|---|---|---|---|---|---|
| Learning | 63 | 28 | 35 | 0 | 1.35 | 1.44 | 0.7260 | 3.62 | 426 ms | 194 ms |
| No safe order | 200 | 91 | 105 | 4 | 1.37 | 1.65 | 0.5373 | 18.74 | 242 ms | 130 ms |
| All that reach a search | 263 | 119 | 140 | 4 | 1.37 | 1.60 | 0.5373 | 18.74 | 667 ms | 324 ms |

| Rules in the cyclic components | Inputs | SMT: median | Total | Graph-based: median | Total | Graph-based / SMT, totals | Speedup: median | Graph-based faster | Within noise | Slower |
|---|---|---|---|---|---|---|---|---|---|---|
| Under 1,000 | 209 | 0.169 ms | 136 ms | 0.097 ms | 59.5 ms | 0.44 | 1.35 | 93 | 112 | 4 |
| 1,000 to 9,999 | 36 | 2.22 ms | 136 ms | 1.54 ms | 86.0 ms | 0.63 | 1.31 | 15 | 21 | 0 |
| 10,000 to 49,999 | 14 | 9.33 ms | 227 ms | 7.19 ms | 108 ms | 0.48 | 1.54 | 7 | 7 | 0 |
| 50,000 or more | 4 | 44.0 ms | 168 ms | 17.5 ms | 69.8 ms | 0.42 | 2.56 | 4 | 0 | 0 |

| Fallback time | under 1 ms | 1 to 10 ms | 10 to 100 ms | 0.1 to 1 s | 1 to 10 s | over 10 s |
|---|---|---|---|---|---|---|
| SMT | 2,524 | 273 | 37 | 0 | 0 | 0 |
| Graph-based | 2,523 | 285 | 26 | 0 | 0 | 0 |

| Slowest inputs (either fallback) | Settled (SMT / graph-based) | Updates | Rules | SMT | Graph-based | Speedup | Dead ends | Synthesis, SMT | Graph-based |
|---|---|---|---|---|---|---|---|---|---|
| `halve-igp/zoo:Ntelos/flows-20/s0` | solver / learn | 58 | 53,074 | 53.2 ms | 21.7 ms | 2.46 | 296 | 1.3 s | 2.5 s |
| `double-igp/ba:50:2/flows-50/s13` | solver / learn | 97 | 79,288 | 52.8 ms | 18.8 ms | 2.81 | 46 | 12.1 s | 12.6 s |
| `halve-igp/ba:50:2/flows-50/s13` | solver / learn | 97 | 79,288 | 51.4 ms | 21.5 ms | 2.39 | 259 | 12.4 s | 13.5 s |
| `double-igp/ba:50:2/flows-50/s12` | solver / learn | 97 | 68,824 | 36.6 ms | 13.4 ms | 2.73 | 79 | 35.3 s | 42.3 s |
| `double-igp/zoo:Ntelos/flows-20/s0` | solver / learn | 58 | 53,074 | 35.4 ms | 9.77 ms | 3.62 | 87 | 1.8 s | 1.9 s |
| `double-igp/zoo:Geant2012/flows-20/s0` | solver / learn | 61 | 46,024 | 33.7 ms | 12.6 ms | 2.68 | 211 | 2.0 s | 1.9 s |
| `double-igp/zoo:Ans/flows-20/s1` | none / none | 25 | 762 | 31.0 ms | 5.72 ms | 5.42 | 176 | 41.9 ms | 19.7 ms |
| `halve-igp/zoo:Geant2012/flows-20/s0` | solver / learn | 61 | 46,024 | 30.2 ms | 9.33 ms | 3.24 | 23 | 1.9 s | 2.0 s |
| `fm2msrr/ba:1000:3/waypoint-eq9/s0` | decomposition / decomposition | 500,234 | 18,992 | 27.5 ms | 29.2 ms | 0.942 | 0 | 2.0 s | 1.5 s |
| `halve-igp/zoo:Oteglobe/flows-10/s0` | decomposition / decomposition | 99 | 155,170 | 27.9 ms | 14.8 ms | 1.89 | 0 | 15.6 s | 14.9 s |
| `halve-igp/ba:50:2/flows-50/s12` | solver / learn | 97 | 68,824 | 26.9 ms | 16.1 ms | 1.66 | 2 | 41.5 s | 46.0 s |
| `double-igp/zoo:UsSignal/flows-20/s1` | greedy / greedy | 78 | 85,909 | 18.8 ms | 26.0 ms | 0.723 | 0 | 42.6 s | 47.4 s |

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
