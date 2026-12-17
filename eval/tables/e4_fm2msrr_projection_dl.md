**E4. fm2msrr: Z3 alone, difference logic, projected beyond its largest finished size, against CURSOR measured**

| routers | updates | measured | projected | 95% prediction interval | lower bound (linear) | CURSOR: whole run | CURSOR: engine | projected / CURSOR whole run |
|---|---|---|---|---|---|---|---|---|
| 4,500 | 10,106,669 | out of memory | 3.9 min | 2.2 – 6.9 min | 2.7 min | 13.7 s | 3.33 s | 17× |
| 5,000 | 12,476,518 | not run | 5.0 min | 2.8 – 8.9 min | 3.4 min | 16.8 s | 4.27 s | 18× |

Z3 alone, difference logic. Fit: t = a·U^b on the 13 finished runs of at least 1 s (U = updates), least squares on the logarithms: b = 1.19, R² = 0.9822; the fit reaches 600 s at 22,470,006 updates. Lower bound: the largest finished time scaled linearly in the updates (129.6 s at 7,986,202 updates). Fitted on the 12 smallest of those runs (up to 6,115,109 updates), the fit gives 192 s (95%: 112 s to 331 s) for the largest, 7,986,202 updates, which took 130 s. Fitted on the 3 smallest of those runs (up to 300,739 updates), the fit gives 126 s (95%: 12.3 s to 1,288 s) for the largest, 7,986,202 updates, which took 130 s.
