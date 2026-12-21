# Graphs explored by the graph-based fallback (`--fallback-search learn`)

29,361 of 29,361 inputs (0 not run yet); 20 shards; 300 s per input.

## By scenario

| Scenario | All | Not analysed | 1 graph (stringent) | 2 | 3 | 4 | 5 | 6-10 | 11-100 | 101-1,000 | over 1,000 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| FM2SCRR | 3,492 | 0 | 3,492 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| SCRR2FM | 3,492 | 0 | 3,492 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MCRR | 3,492 | 0 | 3,492 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| MCRR2FM | 3,492 | 0 | 3,492 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MSRR | 3,546 | 6 | 3,512 | 28 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| Acquisition | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| SplitTo2 | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| DoubleIGPWeight | 5,038 | 237 | 3,398 | 992 | 340 | 2 | 8 | 22 | 31 | 8 | 0 |
| HalveIGPWeight | 5,038 | 237 | 3,398 | 984 | 323 | 1 | 8 | 32 | 46 | 9 | 0 |
| FM2MCRR-Rehome | 8 | 0 | 8 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| DC-refresh | 17 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 3 | 13 |
| All | 29,361 | 480 | 26,030 | 2,004 | 663 | 3 | 16 | 54 | 78 | 20 | 13 |

## IGP scenarios by number of waypoint flows

| Scenario | All | Not analysed | 1 graph (stringent) | 2 | 3 | 4 | 5 | 6-10 | 11-100 | 101-1,000 | over 1,000 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| DoubleIGPWeight, 1 flow | 833 | 10 | 799 | 24 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| DoubleIGPWeight, 2 flows | 833 | 21 | 746 | 65 | 1 | 0 | 0 | 0 | 0 | 0 | 0 |
| DoubleIGPWeight, 3 flows | 833 | 34 | 682 | 111 | 6 | 0 | 0 | 0 | 0 | 0 | 0 |
| DoubleIGPWeight, 5 flows | 833 | 43 | 541 | 220 | 27 | 0 | 0 | 1 | 1 | 0 | 0 |
| DoubleIGPWeight, 10 flows | 833 | 56 | 377 | 299 | 91 | 1 | 1 | 1 | 6 | 1 | 0 |
| DoubleIGPWeight, 20 flows | 833 | 73 | 253 | 266 | 198 | 1 | 4 | 16 | 17 | 5 | 0 |
| DoubleIGPWeight, 50 flows | 40 | 0 | 0 | 7 | 17 | 0 | 3 | 4 | 7 | 2 | 0 |
| HalveIGPWeight, 1 flow | 833 | 10 | 799 | 24 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| HalveIGPWeight, 2 flows | 833 | 21 | 746 | 65 | 1 | 0 | 0 | 0 | 0 | 0 | 0 |
| HalveIGPWeight, 3 flows | 833 | 34 | 682 | 111 | 6 | 0 | 0 | 0 | 0 | 0 | 0 |
| HalveIGPWeight, 5 flows | 833 | 43 | 541 | 220 | 26 | 0 | 1 | 1 | 1 | 0 | 0 |
| HalveIGPWeight, 10 flows | 833 | 56 | 377 | 298 | 86 | 0 | 1 | 6 | 7 | 2 | 0 |
| HalveIGPWeight, 20 flows | 833 | 73 | 253 | 260 | 187 | 1 | 5 | 21 | 28 | 5 | 0 |
| HalveIGPWeight, 50 flows | 40 | 0 | 0 | 6 | 17 | 0 | 1 | 4 | 10 | 2 | 0 |
| IGP, all | 10,076 | 474 | 6,796 | 1,976 | 663 | 3 | 16 | 54 | 77 | 17 | 0 |

## By experiment of the paper

| Experiment | All | Not analysed | 1 graph (stringent) | 2 | 3 | 4 | 5 | 6-10 | 11-100 | 101-1,000 | over 1,000 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| VII-B, VII-F: corpus (Topology Zoo, Abilene, power-law) | 29,282 | 480 | 25,968 | 2,004 | 663 | 3 | 16 | 54 | 77 | 17 | 0 |
| VII-C: scalability (fm2msrr on ba:<n>:3) | 54 | 0 | 54 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| VII-D: data-center hardware refresh | 17 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 3 | 13 |
| VII-E: iBGP and eBGP changes together | 8 | 0 | 8 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

## BGP scenarios by property set

| Scenario | All | Not analysed | 1 graph (stringent) | 2 | 3 | 4 | 5 | 6-10 | 11-100 | 101-1,000 | over 1,000 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| FM2SCRR, reach | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2SCRR, reach+waypoint | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2SCRR, waypoint-egress | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2SCRR, waypoint-eq9 | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| SCRR2FM, reach | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| SCRR2FM, reach+waypoint | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| SCRR2FM, waypoint-egress | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| SCRR2FM, waypoint-eq9 | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MCRR, reach | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MCRR, reach+waypoint | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MCRR, waypoint-egress | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MCRR, waypoint-eq9 | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| MCRR2FM, reach | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| MCRR2FM, reach+waypoint | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| MCRR2FM, waypoint-egress | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| MCRR2FM, waypoint-eq9 | 873 | 0 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MSRR, reach | 891 | 0 | 891 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MSRR, reach+waypoint | 891 | 0 | 891 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MSRR, waypoint-egress | 891 | 0 | 891 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MSRR, waypoint-eq9 | 873 | 6 | 839 | 28 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

## Outcomes

| Scenario | All | Stringent rules | Decomposition | First greedy order | Order after learning | Solver (hand-over) | No safe order | Not analysed: cube budget | Node budget | Time limit | Other | Graphs: median (cyclic) | Max | Max at |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| FM2SCRR | 3,492 | 3,492 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | - | - | - |
| SCRR2FM | 3,492 | 3,492 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | - | - | - |
| FM2MCRR | 3,492 | 3,492 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | - | - | - |
| MCRR2FM | 3,492 | 3,492 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | - | - | - |
| FM2MSRR | 3,546 | 3,512 | 28 | 0 | 0 | 0 | 0 | 0 | 5 | 1 | 0 | 2 | 2 | `fm2msrr/ba:100:3/waypoint-eq9/s18` |
| Acquisition | 873 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | - | - | - |
| SplitTo2 | 873 | 873 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | - | - | - |
| DoubleIGPWeight | 5,038 | 3,398 | 946 | 332 | 25 | 0 | 100 | 100 | 100 | 37 | 0 | 2 | 274 | `double-igp/ba:50:2/flows-50/s14` |
| HalveIGPWeight | 5,038 | 3,398 | 946 | 319 | 38 | 0 | 100 | 99 | 99 | 39 | 0 | 2 | 427 | `halve-igp/ba:50:2/flows-50/s14` |
| FM2MCRR-Rehome | 8 | 8 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | - | - | - |
| DC-refresh | 17 | 0 | 0 | 0 | 4 | 13 | 0 | 0 | 0 | 0 | 0 | 2200 | 2,832 | `clos-refresh/clos:256/swaps-1/s0` |
| All | 29,361 | 26,030 | 1,920 | 651 | 67 | 13 | 200 | 199 | 204 | 77 | 0 | 2 | 2,832 | `clos-refresh/clos:256/swaps-1/s0` |

Stopped at the time limit after the analysis (one thread left): 0
Corpus inputs whose outcome contradicts the corpus run: 0
Errors or unexpected exits: 0
Corpus inputs not analysed in the 60 s corpus run and analysed here: 0; analysed there and not here: 0
Shards with records: 20
