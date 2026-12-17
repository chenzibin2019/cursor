**E4. fm2scrr: Z3 alone, default, projected beyond its largest finished size, against CURSOR measured**

| routers | updates | measured | projected | 95% prediction interval | lower bound (linear) | CURSOR: whole run | CURSOR: engine | projected / CURSOR whole run |
|---|---|---|---|---|---|---|---|---|
| 2,000 | 1,999,000 | over 600 s | 16 min | 13 – 18 min | 11 min | 1.98 s | 284 ms | 474× |
| 2,300 | 2,643,850 | not run | 27 min | 23 – 32 min | 15 min | 2.94 s | 405 ms | 555× |
| 2,600 | 3,378,700 | not run | 44 min | 37 – 53 min | 19 min | 3.40 s | 498 ms | 782× |
| 3,000 | 4,498,500 | not run | 78 min | 65 – 94 min | 25 min | 4.73 s | 684 ms | 993× |
| 3,500 | 6,123,250 | not run | 2.4 h | 2.0 – 2.9 h | 34 min | 6.47 s | 976 ms | 1,337× |
| 4,000 | 7,998,000 | not run | 4.1 h | 3.3 – 5.0 h | 44 min | 8.98 s | 1.26 s | 1,637× |
| 4,500 | 10,122,750 | not run | 6.5 h | 5.2 – 8.1 h | 56 min | 11.2 s | 1.62 s | 2,095× |
| 5,000 | 12,497,500 | not run | 9.9 h | 7.9 – 12.4 h | 69 min | 13.8 s | 2.05 s | 2,578× |

Z3 alone, default. Fit: t = a·U^b on the 7 finished runs of at least 1 s (U = updates), least squares on the logarithms: b = 1.98, R² = 0.9994; the fit reaches 600 s at 1,595,278 updates. Lower bound: the largest finished time scaled linearly in the updates (481.8 s at 1,444,150 updates). Fitted on the 6 smallest of those runs (up to 1,000,405 updates), the fit gives 500 s (95%: 413 s to 606 s) for the largest, 1,444,150 updates, which took 482 s. Fitted on the 3 smallest of those runs (up to 299,925 updates), the fit gives 591 s (95%: 30.6 s to 11,397 s) for the largest, 1,444,150 updates, which took 482 s.
