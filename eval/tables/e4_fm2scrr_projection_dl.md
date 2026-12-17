**E4. fm2scrr: Z3 alone, difference logic, projected beyond its largest finished size, against CURSOR measured**

| routers | updates | measured | projected | 95% prediction interval | lower bound (linear) | CURSOR: whole run | CURSOR: engine | projected / CURSOR whole run |
|---|---|---|---|---|---|---|---|---|
| 5,000 | 12,497,500 | out of memory | 3.6 min | 1.4 – 8.8 min | 2.4 min | 13.8 s | 2.05 s | 15× |

Z3 alone, difference logic. Fit: t = a·U^b on the 13 finished runs of at least 1 s (U = updates), least squares on the logarithms: b = 1.21, R² = 0.9516; the fit reaches 600 s at 29,264,172 updates. Lower bound: the largest finished time scaled linearly in the updates (114.6 s at 10,122,750 updates). Fitted on the 12 smallest of those runs (up to 7,998,000 updates), the fit gives 187 s (95%: 76.1 s to 458 s) for the largest, 10,122,750 updates, which took 115 s. Fitted on the 3 smallest of those runs (up to 499,500 updates), the fit gives 80.1 s (95%: 8.15 s to 788 s) for the largest, 10,122,750 updates, which took 115 s.
