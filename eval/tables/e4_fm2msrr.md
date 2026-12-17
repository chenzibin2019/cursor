**E4. fm2msrr on ba:n:3: the stringent rules against a solver alone**

| routers | updates | rules | CURSOR: ordering | CURSOR: whole run | built-in solver alone: ordering | built-in solver alone: whole run | Z3 alone, default | Z3 alone, difference logic | Z3 default / CURSOR whole run | Z3 difference logic / CURSOR whole run |
|---|---|---|---|---|---|---|---|---|---|---|
| 50 | 1,270 | 350 | 0.05 ms | 7.0 ms | 0.24 ms | 6.7 ms | 24 ms | 25 ms | 3× | 4× |
| 100 | 5,106 | 1,412 | 0.13 ms | 12 ms | 0.76 ms | 11 ms | 59 ms | 59 ms | 5× | 5× |
| 142 | 10,243 | 3,258 | 0.28 ms | 14 ms | 2.1 ms | 16 ms | 118 ms | 125 ms | 8× | 9× |
| 200 | 20,226 | 5,776 | 0.51 ms | 21 ms | 3.6 ms | 24 ms | 225 ms | 213 ms | 11× | 10× |
| 320 | 51,521 | 16,655 | 2.0 ms | 51 ms | 10.0 ms | 56 ms | 671 ms | 476 ms | 13× | 9× |
| 450 | 101,653 | 34,225 | 2.7 ms | 91 ms | 21 ms | 107 ms | 3.16 s | 1.09 s | 35× | 12× |
| 640 | 205,236 | 66,112 | 5.2 ms | 174 ms | 43 ms | 215 ms | 12.2 s | 2.25 s | 70× | 13× |
| 775 | 300,739 | 98,700 | 8.7 ms | 281 ms | 78 ms | 348 ms | 26.5 s | 3.59 s | 94× | 13× |
| 1,000 | 500,234 | 155,907 | 15 ms | 504 ms | 129 ms | 600 ms | 68.6 s | 5.81 s | 136× | 12× |
| 1,200 | 720,002 | 245,767 | 24 ms | 715 ms | 217 ms | 929 ms | 148.8 s | 9.68 s | 208× | 14× |
| 1,415 | 1,000,804 | 317,798 | 36 ms | 1.06 s | 292 ms | 1.29 s | 269.0 s | 12.4 s | 254× | 12× |
| 1,700 | 1,443,972 | 486,168 | 50 ms | 1.56 s | 453 ms | 1.92 s | 563.5 s | 22.9 s | 362× | 15× |
| 2,000 | 1,998,056 | 673,242 | 86 ms | 2.25 s | 667 ms | 2.72 s | over 600 s | 27.3 s | over 267× | 12× |
| 2,300 | 2,641,922 | 885,173 | 126 ms | 3.20 s | 1.03 s | 4.10 s | projected 30 min | 67.5 s | 570× (projected) | 21× |
| 2,600 | 3,375,550 | 1,120,939 | 185 ms | 3.95 s | 1.38 s | 5.11 s | projected 49 min | 48.3 s | 746× (projected) | 12× |
| 3,000 | 4,493,372 | 1,517,430 | 260 ms | 5.61 s | 2.08 s | 7.32 s | projected 86 min | 124.9 s | 918× (projected) | 22× |
| 3,500 | 6,115,109 | 2,050,086 | 402 ms | 7.97 s | 3.06 s | 10.4 s | projected 2.6 h | 161.3 s | 1,179× (projected) | 20× |
| 4,000 | 7,986,202 | 2,738,279 | 529 ms | 10.4 s | 4.01 s | 13.7 s | projected 4.4 h | 129.6 s | 1,527× (projected) | 12× |
| 4,500 | 10,106,669 | 3,242,514 | 636 ms | 13.7 s | 5.52 s | 18.4 s | projected 7.0 h | out of memory after 52.8 s | 1,827× (projected) |  |
| 5,000 | 12,476,518 | 4,142,477 | 865 ms | 16.8 s | 6.48 s | 21.8 s | projected 10.5 h | projected 5.0 min | 2,249× (projected) | 18× (projected) |

Ordering: the time from the normalized rules to the checked order (the stringent levels for CURSOR, the solver for the solver alone), both with the final check. Whole run: the `cursor synth` process, reading the instance included. Z3 alone: Z3 on the paper's plain formula of the same rules, reading the formula included, without the analysis that derives the rules; default: its default configuration; difference logic: smt.auto_config=false smt.arith.solver=1. Each run of Z3 is capped at 600 s and 12 GiB and not run at larger sizes after it first does not finish; a value marked projected comes from the power fit of its finished times of at least 1 s on the number of updates. Z3 takes 11 ms on a trivial formula (starting the process), so that much of every Z3 time is a floor.
