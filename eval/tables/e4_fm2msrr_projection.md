**E4. fm2msrr: Z3 alone, default, projected beyond its largest finished size, against CURSOR measured**

| routers | updates | measured | projected | 95% prediction interval | lower bound (linear) | CURSOR: whole run | CURSOR: engine | projected / CURSOR whole run |
|---|---|---|---|---|---|---|---|---|
| 2,000 | 1,998,056 | over 600 s | 18 min | 16 – 19 min | 13 min | 2.25 s | 527 ms | 470× |
| 2,300 | 2,641,922 | not run | 30 min | 28 – 33 min | 17 min | 3.20 s | 779 ms | 570× |
| 2,600 | 3,375,550 | not run | 49 min | 45 – 53 min | 22 min | 3.95 s | 969 ms | 746× |
| 3,000 | 4,493,372 | not run | 86 min | 79 – 94 min | 29 min | 5.61 s | 1.41 s | 918× |
| 3,500 | 6,115,109 | not run | 2.6 h | 2.4 – 2.9 h | 40 min | 7.97 s | 1.97 s | 1,179× |
| 4,000 | 7,986,202 | not run | 4.4 h | 4.0 – 4.9 h | 52 min | 10.4 s | 2.60 s | 1,527× |
| 4,500 | 10,106,669 | not run | 7.0 h | 6.3 – 7.7 h | 66 min | 13.7 s | 3.33 s | 1,827× |
| 5,000 | 12,476,518 | not run | 10.5 h | 9.4 – 11.7 h | 81 min | 16.8 s | 4.27 s | 2,249× |

Z3 alone, default. Fit: t = a·U^b on the 7 finished runs of at least 1 s (U = updates), least squares on the logarithms: b = 1.95, R² = 0.9999; the fit reaches 600 s at 1,495,309 updates. Lower bound: the largest finished time scaled linearly in the updates (563.5 s at 1,443,972 updates). Fitted on the 6 smallest of those runs (up to 1,000,804 updates), the fit gives 558 s (95%: 508 s to 614 s) for the largest, 1,443,972 updates, which took 564 s. Fitted on the 3 smallest of those runs (up to 300,739 updates), the fit gives 566 s (95%: 272 s to 1,177 s) for the largest, 1,443,972 updates, which took 564 s.
