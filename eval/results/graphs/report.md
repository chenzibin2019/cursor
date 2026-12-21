# Graphs explored by the graph-based fallback (`--fallback-search learn`)

27,888 of 29,361 inputs (1473 not run yet); 20 shards; 300 s per input.

## By scenario

| Scenario | All | Not analysed | 1 graph (stringent) | 2 | 3 | 4 | 5 | 6-10 | 11-100 | 101-1,000 | over 1,000 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| FM2SCRR | 3,342 | 0 | 3,342 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| SCRR2FM | 3,316 | 0 | 3,316 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MCRR | 3,324 | 0 | 3,324 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| MCRR2FM | 3,303 | 0 | 3,303 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MSRR | 3,362 | 4 | 3,333 | 25 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| Acquisition | 829 | 0 | 829 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| SplitTo2 | 818 | 0 | 818 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| DoubleIGPWeight | 4,793 | 225 | 3,235 | 938 | 326 | 2 | 8 | 22 | 29 | 8 | 0 |
| HalveIGPWeight | 4,777 | 225 | 3,221 | 932 | 308 | 1 | 8 | 28 | 45 | 9 | 0 |
| FM2MCRR-Rehome | 8 | 0 | 8 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| DC-refresh | 16 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 3 | 12 |
| All | 27,888 | 454 | 24,729 | 1,895 | 634 | 3 | 16 | 50 | 75 | 20 | 12 |

## IGP scenarios by number of waypoint flows

| Scenario | All | Not analysed | 1 graph (stringent) | 2 | 3 | 4 | 5 | 6-10 | 11-100 | 101-1,000 | over 1,000 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| DoubleIGPWeight, 1 flow | 787 | 10 | 755 | 22 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| DoubleIGPWeight, 2 flows | 801 | 20 | 718 | 62 | 1 | 0 | 0 | 0 | 0 | 0 | 0 |
| DoubleIGPWeight, 3 flows | 781 | 33 | 641 | 101 | 6 | 0 | 0 | 0 | 0 | 0 | 0 |
| DoubleIGPWeight, 5 flows | 795 | 38 | 519 | 209 | 27 | 0 | 0 | 1 | 1 | 0 | 0 |
| DoubleIGPWeight, 10 flows | 800 | 54 | 361 | 286 | 89 | 1 | 1 | 1 | 6 | 1 | 0 |
| DoubleIGPWeight, 20 flows | 794 | 70 | 241 | 252 | 190 | 1 | 4 | 16 | 15 | 5 | 0 |
| DoubleIGPWeight, 50 flows | 35 | 0 | 0 | 6 | 13 | 0 | 3 | 4 | 7 | 2 | 0 |
| HalveIGPWeight, 1 flow | 783 | 10 | 750 | 23 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| HalveIGPWeight, 2 flows | 789 | 21 | 703 | 64 | 1 | 0 | 0 | 0 | 0 | 0 | 0 |
| HalveIGPWeight, 3 flows | 795 | 29 | 654 | 106 | 6 | 0 | 0 | 0 | 0 | 0 | 0 |
| HalveIGPWeight, 5 flows | 794 | 41 | 515 | 211 | 24 | 0 | 1 | 1 | 1 | 0 | 0 |
| HalveIGPWeight, 10 flows | 786 | 53 | 358 | 279 | 82 | 0 | 1 | 4 | 7 | 2 | 0 |
| HalveIGPWeight, 20 flows | 791 | 71 | 241 | 243 | 178 | 1 | 5 | 19 | 28 | 5 | 0 |
| HalveIGPWeight, 50 flows | 39 | 0 | 0 | 6 | 17 | 0 | 1 | 4 | 9 | 2 | 0 |
| IGP, all | 9,570 | 450 | 6,456 | 1,870 | 634 | 3 | 16 | 50 | 74 | 17 | 0 |

## By experiment of the paper

| Experiment | All | Not analysed | 1 graph (stringent) | 2 | 3 | 4 | 5 | 6-10 | 11-100 | 101-1,000 | over 1,000 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| VII-B, VII-F: corpus (Topology Zoo, Abilene, power-law) | 27,812 | 454 | 24,669 | 1,895 | 634 | 3 | 16 | 50 | 74 | 17 | 0 |
| VII-C: scalability (fm2msrr on ba:<n>:3) | 52 | 0 | 52 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| VII-D: data-center hardware refresh | 16 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 3 | 12 |
| VII-E: iBGP and eBGP changes together | 8 | 0 | 8 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

## BGP scenarios by property set

| Scenario | All | Not analysed | 1 graph (stringent) | 2 | 3 | 4 | 5 | 6-10 | 11-100 | 101-1,000 | over 1,000 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| FM2SCRR, reach | 842 | 0 | 842 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2SCRR, reach+waypoint | 835 | 0 | 835 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2SCRR, waypoint-egress | 830 | 0 | 830 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2SCRR, waypoint-eq9 | 835 | 0 | 835 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| SCRR2FM, reach | 827 | 0 | 827 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| SCRR2FM, reach+waypoint | 826 | 0 | 826 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| SCRR2FM, waypoint-egress | 836 | 0 | 836 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| SCRR2FM, waypoint-eq9 | 827 | 0 | 827 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MCRR, reach | 828 | 0 | 828 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MCRR, reach+waypoint | 828 | 0 | 828 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MCRR, waypoint-egress | 837 | 0 | 837 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MCRR, waypoint-eq9 | 831 | 0 | 831 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| MCRR2FM, reach | 832 | 0 | 832 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| MCRR2FM, reach+waypoint | 824 | 0 | 824 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| MCRR2FM, waypoint-egress | 823 | 0 | 823 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| MCRR2FM, waypoint-eq9 | 824 | 0 | 824 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MSRR, reach | 846 | 0 | 846 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MSRR, reach+waypoint | 836 | 0 | 836 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MSRR, waypoint-egress | 851 | 0 | 851 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| FM2MSRR, waypoint-eq9 | 829 | 4 | 800 | 25 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

## Outcomes

| Scenario | All | Stringent rules | Decomposition | First greedy order | Order after learning | Solver (hand-over) | No safe order | Not analysed: cube budget | Node budget | Time limit | Other | Graphs: median (cyclic) | Max | Max at |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| FM2SCRR | 3,342 | 3,342 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | - | - | - |
| SCRR2FM | 3,316 | 3,316 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | - | - | - |
| FM2MCRR | 3,324 | 3,324 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | - | - | - |
| MCRR2FM | 3,303 | 3,303 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | - | - | - |
| FM2MSRR | 3,362 | 3,333 | 25 | 0 | 0 | 0 | 0 | 0 | 4 | 0 | 0 | 2 | 2 | `fm2msrr/ba:100:3/waypoint-eq9/s13` |
| Acquisition | 829 | 829 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | - | - | - |
| SplitTo2 | 818 | 818 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | - | - | - |
| DoubleIGPWeight | 4,793 | 3,235 | 897 | 317 | 24 | 0 | 95 | 96 | 94 | 35 | 0 | 2 | 274 | `double-igp/ba:50:2/flows-50/s14` |
| HalveIGPWeight | 4,777 | 3,221 | 896 | 302 | 36 | 0 | 97 | 94 | 95 | 36 | 0 | 2 | 427 | `halve-igp/ba:50:2/flows-50/s14` |
| FM2MCRR-Rehome | 8 | 8 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | - | - | - |
| DC-refresh | 16 | 0 | 0 | 0 | 4 | 12 | 0 | 0 | 0 | 0 | 0 | 2205 | 2,832 | `clos-refresh/clos:256/swaps-1/s0` |
| All | 27,888 | 24,729 | 1,818 | 619 | 64 | 12 | 192 | 190 | 193 | 71 | 0 | 2 | 2,832 | `clos-refresh/clos:256/swaps-1/s0` |

Stopped at the time limit after the analysis (one thread left): 0
Corpus inputs whose outcome contradicts the corpus run: 0
Errors or unexpected exits: 0
Corpus inputs not analysed in the 60 s corpus run and analysed here: 0; analysed there and not here: 0
Shards with records: 19
Not run yet: acquisition/ba:200:3/reach/s17, acquisition/ba:450:3/reach/s3, acquisition/ba:50:2/reach/s14, acquisition/zoo:Arnes/reach/s2, acquisition/zoo:Arpanet19719/reach/s1, acquisition/zoo:Atmnet/reach/s1, acquisition/zoo:Belnet2007/reach/s2, acquisition/zoo:Belnet2010/reach/s2, acquisition/zoo:Dfn/reach/s1, acquisition/zoo:Forthnet/reach/s0, acquisition/zoo:Gambia/reach/s2, acquisition/zoo:Garr200112/reach/s0, acquisition/zoo:Getnet/reach/s0, acquisition/zoo:Getnet/reach/s1, acquisition/zoo:Globalcenter/reach/s2, acquisition/zoo:Globenet/reach/s2, acquisition/zoo:Gridnet/reach/s1, acquisition/zoo:GtsHungary/reach/s1, acquisition/zoo:GtsSlovakia/reach/s2, acquisition/zoo:HiberniaGlobal/reach/s1 ...
