**E4. fm2scrr on ba:n:3: the stringent rules against a solver alone**

| routers | updates | rules | CURSOR: ordering | CURSOR: whole run | built-in solver alone: ordering | built-in solver alone: whole run | Z3 alone, default | Z3 alone, difference logic | Z3 default / CURSOR whole run | Z3 difference logic / CURSOR whole run |
|---|---|---|---|---|---|---|---|---|---|---|
| 50 | 1,225 | 230 | 0.04 ms | 8.6 ms | 0.30 ms | 6.9 ms | 40 ms | 23 ms | 5× | 3× |
| 100 | 4,950 | 846 | 0.11 ms | 9.6 ms | 0.73 ms | 13 ms | 50 ms | 46 ms | 5× | 5× |
| 142 | 10,011 | 1,869 | 0.20 ms | 14 ms | 2.1 ms | 20 ms | 90 ms | 82 ms | 7× | 6× |
| 200 | 19,900 | 3,770 | 0.37 ms | 24 ms | 3.2 ms | 25 ms | 196 ms | 169 ms | 8× | 7× |
| 320 | 51,040 | 9,680 | 1.4 ms | 46 ms | 7.6 ms | 51 ms | 577 ms | 362 ms | 13× | 8× |
| 450 | 101,025 | 19,170 | 2.2 ms | 100 ms | 15 ms | 102 ms | 2.35 s | 780 ms | 24× | 8× |
| 640 | 204,480 | 38,816 | 4.5 ms | 179 ms | 34 ms | 201 ms | 11.0 s | 1.67 s | 62× | 9× |
| 775 | 299,925 | 56,595 | 7.5 ms | 298 ms | 54 ms | 329 ms | 21.9 s | 2.34 s | 74× | 8× |
| 1,000 | 499,500 | 94,850 | 11 ms | 474 ms | 93 ms | 562 ms | 61.0 s | 4.04 s | 129× | 9× |
| 1,200 | 719,400 | 136,620 | 17 ms | 704 ms | 143 ms | 834 ms | 123.2 s | 6.53 s | 175× | 9× |
| 1,415 | 1,000,405 | 189,363 | 27 ms | 981 ms | 203 ms | 1.15 s | 234.9 s | 8.89 s | 239× | 9× |
| 1,700 | 1,444,150 | 274,295 | 45 ms | 1.46 s | 325 ms | 1.79 s | 481.8 s | 16.1 s | 331× | 11× |
| 2,000 | 1,999,000 | 379,700 | 52 ms | 1.98 s | 430 ms | 2.37 s | over 600 s | 20.5 s | over 303× | 10× |
| 2,300 | 2,643,850 | 502,205 | 81 ms | 2.94 s | 584 ms | 3.18 s | projected 27 min | 25.3 s | 555× (projected) | 9× |
| 2,600 | 3,378,700 | 641,810 | 103 ms | 3.40 s | 777 ms | 4.14 s | projected 44 min | 65.1 s | 782× (projected) | 19× |
| 3,000 | 4,498,500 | 854,550 | 141 ms | 4.73 s | 1.13 s | 5.96 s | projected 78 min | 46.3 s | 993× (projected) | 10× |
| 3,500 | 6,123,250 | 1,163,225 | 245 ms | 6.47 s | 1.67 s | 7.88 s | projected 2.4 h | 229.7 s | 1,337× (projected) | 36× |
| 4,000 | 7,998,000 | 1,519,400 | 300 ms | 8.98 s | 2.18 s | 10.8 s | projected 4.1 h | 102.4 s | 1,637× (projected) | 11× |
| 4,500 | 10,122,750 | 1,919,026 | 406 ms | 11.2 s | 3.02 s | 13.9 s | projected 6.5 h | 114.6 s | 2,095× (projected) | 10× |
| 5,000 | 12,497,500 | 2,374,250 | 522 ms | 13.8 s | 3.96 s | 17.4 s | projected 9.9 h | out of memory after 46.1 s | 2,578× (projected) |  |

Ordering: the time from the normalized rules to the checked order (the stringent levels for CURSOR, the solver for the solver alone), both with the final check. Whole run: the `cursor synth` process, reading the instance included. Z3 alone: Z3 on the paper's plain formula of the same rules, reading the formula included, without the analysis that derives the rules; default: its default configuration; difference logic: smt.auto_config=false smt.arith.solver=1. Each run of Z3 is capped at 600 s and 12 GiB and not run at larger sizes after it first does not finish; a value marked projected comes from the power fit of its finished times of at least 1 s on the number of updates. Z3 takes 11 ms on a trivial formula (starting the process), so that much of every Z3 time is a floor.
