# CURSOR

A Rust implementation of CURSOR (Chen and Gao, "CURSOR: Configuration Update Synthesis Through Order
Rules"). Given an initial network configuration, a set of updates that lead to a target
configuration, and safety properties, it finds an order of the updates in which every intermediate
configuration satisfies the properties.

The whole computation is one symbolic execution. Each update gets a Boolean variable (applied or
not), routing is computed once with those variables left symbolic, and every intermediate result
carries a BDD that says in which configuration states it holds. The tool never builds or simulates a
configuration state: not the 2^n possible ones, and not the n + 1 along the order it returns.

The order is found in two steps, as in the paper. The level-based synthesis on the stringent rules
comes first. If those rules are cyclic, the A-B rules themselves are solved exactly (the paper's SMT
fallback): the tool returns an order, or proves that no safe order exists and names rules that
exclude each other.

Measured on 4 cores, for the scenario of the paper's scalability experiment (a full iBGP mesh
becomes route-reflector clusters while the weight of every cross-cluster link is doubled;
reachability of every prefix is preserved):

| Routers | Updates | Engine | Whole run, reading the instance included |
|---|---|---|---|
| 450 | 101,653 | 23 ms | 102 ms |
| 1,000 | 500,234 | 121 ms | 551 ms |

[Results](#results) has the tables for the other scenarios (among them `fm2mcrr-rehome`, which moves
eBGP sessions during the same iBGP migration), for the fallback and for a data-center change (a
hardware refresh of a Clos fabric under an ECMP redundancy requirement), and
[Limits](#limits) says where the tool stops: IGP weight changes are the hard case, and a waypoint
flow whose rules number in the hundreds of thousands is where it ends.

## Quick start

```bash
cargo build --release
```

The `cursor` binary uses the mimalloc allocator, which cargo compiles from C, so the build needs a C
compiler. `cargo build --release --no-default-features` uses the system allocator instead. The
output is the same; the five runs compared under "What the main techniques bought" then take 22% to
71% longer and need 7% to 38% less memory.

```bash
./target/release/cursor synth examples/fig1.json --rules
```

`examples/fig1.json` is Fig. 1 of the paper: four routers in an iBGP full mesh, R3 announces a
prefix, three sessions are removed and two routers become route-reflector clients. The answer
(reformatted):

```json
{ "updates": 5, "rules": 3,
  "levels": [["rr-R1-R3", "rr-R2-R4"], ["rm-R1-R4", "rm-R2-R3", "rm-R3-R4"]],
  "sequence": ["rr-R1-R3", "rr-R2-R4", "rm-R1-R4", "rm-R2-R3", "rm-R3-R4"],
  "rule_list": [
    {"one_of": ["rr-R1-R3"], "before_last_of": ["rm-R2-R3"], "property": "reachability R2 -> prefix d"},
    {"one_of": ["rr-R2-R4"], "before_last_of": ["rm-R1-R4", "rm-R3-R4"], "property": "reachability R4 -> prefix d"},
    {"one_of": ["rr-R1-R3", "rr-R2-R4"], "before_last_of": ["rm-R3-R4"], "property": "reachability R4 -> prefix d"}
  ] }
```

Apply level 0 first; inside a level any order is safe. Each rule is one A-B rule of the paper: one
of `one_of` must be applied before the last of `before_last_of`.

A larger run, a full iBGP mesh of 450 routers migrated to route-reflector clusters (101,653
updates):

```bash
./target/release/cursor gen fm2msrr --topology ba:450:3 -o instance.json
```

```bash
./target/release/cursor synth instance.json --stats -o order.json
```

`cursor gen --help` and `cursor synth --help` list every option. Exit codes of `synth`:

| Code | Meaning |
|---|---|
| 0 | an order was found |
| 3 | the initial or the target configuration itself violates a property, so no order exists (`examples/fig3.json`) |
| 5 | no safe order exists: the stringent rules are cyclic and the fallback proved that no order satisfies the A-B rules; the message lists rules that exclude each other |
| 4 | only with `--no-fallback`: the stringent rules are cyclic, so the level-based synthesis finds no order, although one may exist |
| 2 | usage error |
| 1 | anything else: unreadable input, invalid model, a budget exceeded (`--max-cubes`, `--max-nodes`, `--max-conflicts`) |

`synth --igp-order first-use|boundary` sets the BDD variable order of the IGP runs (default `boundary`, computed before each run).
`synth --no-igp-refine` gives every run of an IGP task a variable for every update in its cost corridor; by default the update set is refined, round by round, to the updates on shortest paths from the run's sources (same rules as functions, usually far smaller BDDs on large inputs).
`synth --cover-order same|weight` sets the variable order in which the cover of a violation is extracted (default `weight`: a large violation is rebuilt with its most influential updates on top when that keeps it small; same rules as functions, their number can differ).

## The four choices

| | Choice | Why |
|---|---|---|
| Language | Rust (stable) | No garbage collector, explicit memory layout, monomorphized generics; rayon for the per-task parallelism. Every crate is `#![forbid(unsafe_code)]`. |
| BDD engine | `cursor-bdd`, written in this repository | The workload is millions of small BDDs over a few variables each, drawn from 10^5 or more update variables, each living for one task. The kernel is built for that: one arena per task that is reset and not garbage-collected, variables numbered locally on first use, the newest variable on top of the order. |
| Symbolic execution engine | `cursor-core`, written in this repository | Program-level engines (KLEE, angr, haybale) execute code one path at a time and ask an SMT solver at each branch. Here the "program" is fixed routing semantics and every branch condition is a Boolean function of the update variables, so a BDD decides it exactly and no solver is needed. `cursor-core` is a value-summary engine: every value is a set of guarded alternatives, merged at every join. |
| Search of the fallback | built in (`cursor-rules`): by default the learn search, Kahn's loop on the A-B rules, which learns a new A-B rule at each dead end; `--fallback-search solver` gives a CDCL SAT core with "the chosen order pairs have no cycle" as its theory, which also takes over a component after 1,000 dead ends | The paper hands the A-B rules to an SMT solver. Each rule is a disjunction of atoms "u before w", and an assignment is consistent iff the chosen pairs form no cycle, so a SAT core with one small theory decides it. The learn search decides the same question on the rules themselves, and on the corpus inputs that need a search it takes half the solver's time (Results, "The two searches timed side by side"). Building both in lets the steps in front of them (Results, "The fallback on the A-B rules") drive them round by round, and the tool keeps no dependency outside Rust. `cursor synth --smt2` writes the paper's formula for any SMT-LIB solver; Z3 was the reference in the evaluation. |

The BDD choice was made by measurement against OxiDD 0.13, a general-purpose BDD library in Rust
with complement edges, on workloads shaped like this tool's (`cargo run -p cursor-bdd --release
--example gate`):

| Workload | `cursor-bdd` | OxiDD | Ratio |
|---|---|---|---|
| Tiny guards: 2,000 tasks, each 2,000 mixed operations on functions of 2 to 6 variables out of 100,000 | 149 ns per operation | 470 ns | 3.2 |
| Weight sums: the guards "the selected weights sum to c" over 16 to 24 variables | 22.7 ns per operation | 193 ns | 8.5 |
| Prime covers of the weight-sum guards over 16 variables | 272 ns per cube | 5,996 ns | 22 |
| Prime covers of random 3-literal DNFs with 50 to 500 cubes | 38 µs per cube | 82 µs | 2.1 |
| One `and` call that ends in a terminal case | 0.7 ns | 48 ns | |

Both engines compute the same functions in the same variable order (checksums are compared). OxiDD
ran single-threaded with the best apply-cache size and garbage-collection interval of a sweep; its
cover extraction is the same recursion written against its public API. The comparison says that a
per-task arena suits this workload. It says nothing about large diagrams, which is what OxiDD is
built for.

## How the paper maps to symbolic execution

| Symbolic execution | Paper | Code |
|---|---|---|
| Symbolic input | `v_i`, one per update | a BDD variable, created on first use |
| Path condition | configuration state `s` | a `Bdd` guard |
| Symbolic value | route with entries `(c : s)` | `Sym<V>`: distinct values with disjoint guards |
| Branch on a symbolic input | PropagateRoute (Alg. 1), case 3 | conjunction of the guard with the literal |
| Infeasible branch | PropagateRoute, cases 1 and 2 | the conjunction is empty and is dropped |
| State merge | MergeRoute (Alg. 2), `f_sel` (Eq. 6) | `sweep`: in rank order, each candidate takes the states not yet taken |
| Failed assertion | a property violated | one violation BDD per property instance |
| Counterexamples | DNF clauses | a prime irredundant cover of the violation; one A-B rule per cube |

The pipeline:

```
instance (JSON): initial configuration, updates, properties
  slice         which destinations and prefixes are asked about; what is static
  tasks         one per IGP destination, one per group of BGP prefix classes; run in parallel,
                each in its own BDD manager
    IGP         symbolic Dijkstra -> label DAG -> property DPs -> violation BDDs
    BGP         route multiplexing graph, push propagation, tiered selection -> violation BDDs
  cover         prime irredundant cover of each violation -> clauses
  rules         normalize (dedup, subsumption) -> stringent rules -> levels -> sequence
  fallback      only if the stringent rules are cyclic: the A-B rules, solved exactly
                (settle by the stringent rules -> greedy order -> learn search on violated rules)
  check         the sequence against every clause (linear; no routing is recomputed)
```

## Results

All numbers were measured on one machine: 4 virtual cores (Intel Xeon, 2.1 GHz), 15 GB of memory,
Linux, rustc 1.97, 4 worker threads unless a row says otherwise. "Engine" is the time of
`synthesize`: slicing, symbolic execution, covers, rules, levels and the final check. "Whole run" is
the `cursor synth` process, which also reads and parses the instance and writes the order. Peak
memory is the peak resident set size of that process. A time is the best of seven runs in the
scaling table, the all-egress rows, the phase table, the thread comparison and the table of the BGP
scenarios, and the best of three in the shared-prefix rows; engine time and whole-run time are each
the smallest seen. Runs that fail or take seconds, the ten seeds, the sweep and the IGP tables are
single runs. The machine is virtual and its speed varies: the same run has taken up to 45% longer
at another time of day. Times are comparable within a table, and every comparison of two builds or
two settings below was measured in the same pass.

### Scaling: full mesh to route-reflector clusters with weight changes (`fm2msrr`)

This is the scenario of the paper's scalability experiment (section VII-C, Fig. 9): a full iBGP mesh
on a power-law topology (`ba:<n>:3`) becomes several route-reflector clusters, and the weight of
every cross-cluster link is doubled. Updates are counted as in the instance: one per session removed
or changed and one per weight change. Every run below returns an order in two levels.

| Routers | Updates | Reachability | Reachability and waypoint | Waypoint only |
|---|---|---|---|---|
| 100 | 5,106 | 2.2 ms; 1,412 rules | 2.1 ms; 1,412 rules | 0.9 ms; 108 rules |
| 142 | 10,243 | 4.1 ms; 3,258 rules | 5.5 ms; 3,258 rules | 2.0 ms; 644 rules |
| 200 | 20,226 | 6.2 ms; 5,776 rules | 5.9 ms; 5,776 rules | 1.6 ms; 147 rules |
| 320 | 51,521 | 12 ms; 16,655 rules | 18 ms; 16,655 rules | 4.4 ms; 289 rules |
| 450 | 101,653 | 23 ms; 34,225 rules | 27 ms; 34,225 rules | 6.5 ms; 718 rules |
| 640 | 205,236 | 48 ms; 66,112 rules | 56 ms; 66,112 rules | 13 ms; 550 rules |
| 775 | 300,739 | 72 ms; 98,700 rules | 96 ms; 98,700 rules | 22 ms; 1,288 rules |
| 1,000 | 500,234 | 121 ms; 155,907 rules | 147 ms; 155,907 rules | 38 ms; 750 rules |

- **Reachability**, the property of Fig. 9(a), asks that every router keeps a route to the prefix of
  every egress router (one router in ten is an egress).
- **Reachability and waypoint** adds a prefix announced by a preferred and a backup egress and asks
  that routers keep reaching it through the preferred one (`--primary-prefix`).
- **Waypoint only** is this repository's reading of Fig. 9(b). It drops the reachability properties
  (`--waypoints-only`) and reads the waypoint as the paper words it, "require the egress point to
  always be chosen" (`--egress-waypoints`). The next section says why this column needs that
  reading.
- **Every router an egress**: with `--egresses 450` the 450-router instance has 450 prefixes and
  202,500 reachability instances instead of 20,250. The engine takes 146 ms (whole run 230 ms;
  100,366 rules; two levels). With 1,000 routers, all of them egresses, there are a million
  instances and 500,234 updates: 892 ms (whole run 1.43 s; 497,325 rules; 474 MB).
- **Other seeds.** The table has one instance per size (seed 0). With seeds 0 to 9 at 450 routers
  (single runs) every run returns an order in two levels. The engine takes 23 ms to 35 ms for
  reachability, 29 ms to 37 ms with the waypoints added and 6.7 ms to 12 ms for waypoint only; the
  number of rules lies between 29,907 and 34,247 (334 to 1,708 for waypoint only).

The paper reports for this experiment that its implementation "can derive one safe order of applying
updates within three hours when the number of updates grows to 100,000". The numbers above are not a
like-for-like comparison: the machines differ, and the instances come from this repository's
generator, because the paper does not give its generator's parameters.

Where the time of a whole run goes:

| Phase | 101,653 updates | 500,234 updates |
|---|---|---|
| Read and parse the JSON instance | 46 ms | 227 ms |
| Build the model: names to ids, validation | 24 ms | 165 ms |
| Engine: slice, build the route multiplexing graph | 4.3 ms | 30 ms |
| Engine: symbolic execution and covers (4 threads) | 6.5 ms | 24 ms |
| Engine: merge and normalize the rules | 9.2 ms | 55 ms |
| Engine: levels and the final check | 2.7 ms | 16 ms |
| Write the order | 3.9 ms | 21 ms |
| Whole process | 102 ms | 551 ms |
| Peak memory | 92 MB | 378 MB |
| Instance file | 11.5 MB | 56.8 MB |

At this size the symbolic execution is no longer the largest part: reading the instance and building
the model from it is 68% to 71% of a run. The symbolic phase is also the only one that runs in
parallel. In a separate set of runs at 500,234 updates it takes 66 ms, 34 ms and 20 ms on 1, 2 and 4
threads, and the engine as a whole 178 ms, 139 ms and 120 ms.

### The waypoint property, in two readings

A waypoint towards a prefix has two possible meanings when the waypoint is itself an egress:

- **Default (Eq. 9):** the forwarding path, to whichever egress the source selects, traverses the
  waypoint. Its violation depends on the selection and on the IGP path, so under changing weights
  its rules mix session updates with weight updates.
- **Egress reading (`--egress-waypoints`):** the source selects the waypoint as its egress. Its
  violation depends on the selection only. It contains the default violation, so an order found with
  it is also safe under the default reading.

With the reachability properties present, the default reading needed no IGP analysis in any instance
measured here (the eight sizes above and the ten seeds). The rules of the reachability properties
already exclude every state in which a router selects the backup egress, a waypoint can only be
violated in such a state, and the engine sees that from the route selection alone (see "What the
main techniques bought"). What the waypoints add to the engine time in the scaling table (147 ms
against 121 ms at 1,000 routers) is the route selection for that prefix and this check. That is a
property of these instances, not a guarantee: a waypoint rule that nothing covers is computed
exactly in a second round.

Without the reachability properties (`--waypoints-only`) nothing covers the waypoint rules, and on
`fm2msrr` the stringent form of the default reading's rules is cyclic at six of the eight sizes; at
the other two the exact analysis exceeds the node budget first. Where the rules are cyclic, the
fallback finds an order:

| Routers | Updates | Default reading, level-based synthesis alone (`--no-fallback`) | Default reading, with the fallback | `--egress-waypoints` |
|---|---|---|---|---|
| 100 | 5,106 | cyclic rules (exit 4) after 15 ms | 16 ms; 2,258 rules; 10 levels | 0.9 ms; 108 rules |
| 142 | 10,243 | cyclic rules after 58 ms | 71 ms; 3,988 rules; 8 levels | 2.0 ms; 644 rules |
| 200 | 20,226 | cyclic rules after 48 ms | 60 ms; 1,161 rules; 7 levels | 1.6 ms; 147 rules |
| 320 | 51,521 | cyclic rules after 167 ms | 156 ms; 3,349 rules; 8 levels | 4.4 ms; 289 rules |
| 450 | 101,653 | cyclic rules after 2.50 s | 2.48 s; 7,046 rules; 12 levels | 6.5 ms; 718 rules |
| 640 | 205,236 | over the node budget (exit 1) after 16.7 s | over the node budget after 17.0 s | 13 ms; 550 rules |
| 775 | 300,739 | over the node budget after 15.6 s | over the node budget after 15.6 s | 22 ms; 1,288 rules |
| 1,000 | 500,234 | cyclic rules after 1.84 s | 1.99 s; 18,992 rules; 12 levels | 38 ms; 750 rules |

All columns are engine times; the default reading's are single runs, so its two columns differ by
noise more than by the fallback, which takes 1.3 ms to 36 ms here and settles every one of these
inputs in its second step, without a search. A run that ends with exit code 4 names one cycle of
the stringent rules; at 450 routers, for example, two rules for the same waypoint that each put a
weight update of one before a weight update of the other. The cycles are specific to weight
changes: `fm2mcrr`, the same migration without them, gives an order in two levels under both
readings (at 450 routers 17 ms and 690 rules under the default reading, 7.4 ms and 718 rules under
the egress reading; at 1,000 routers 53 ms and 742 rules, 42 ms and 750 rules).

### Every BGP scenario at 100,000 updates

`ba:450:3` (450 routers, 1,344 links), default generator parameters, 4 threads.

| Scenario | Updates | Rules | Levels | Engine | Whole run | Peak memory |
|---|---|---|---|---|---|---|
| `fm2scrr` | 101,025 | 19,170 | 2 | 14 ms | 106 ms | 92 MB |
| `scrr2fm` | 101,025 | 19,170 | 2 | 13 ms | 78 ms | 84 MB |
| `fm2mcrr` | 100,794 | 34,225 | 2 | 23 ms | 127 ms | 92 MB |
| `mcrr2fm` | 100,794 | 34,225 | 2 | 24 ms | 86 ms | 98 MB |
| `fm2msrr` | 101,653 | 34,225 | 2 | 23 ms | 107 ms | 92 MB |
| `acquisition` | 72,042 | 15,009 | 2 | 47 ms | 115 ms | 98 MB |
| `split` | 72,042 | 15,009 | 2 | 46 ms | 96 ms | 96 MB |

### iBGP and eBGP changes together (`fm2mcrr-rehome`)

`fm2mcrr-rehome` mixes the iBGP migration of the scaling experiment with eBGP changes. Like `fm2*rr`,
it is the same change at every size; only the number of routers differs.

**The scenario.** A network with a full iBGP mesh moves to route-reflector clusters exactly as in
`fm2mcrr`: same reflectors, clusters, sessions, session updates and properties for a given seed. In
the same programme the operator retires its legacy edge routers. The eBGP session of every egress
router (one router in ten, each the only announcer of its prefix `p-<o>`) is re-terminated on a
router of the same cluster. This is what happens when a PoP's edge router is replaced and its
customer or peering circuit moves to a router next to it (one to three hops away in these
instances). As in practice, a move is two eBGP changes: `up-<new>-<old>` brings the session up on
the new router, so the neighbouring AS's route appears there, and `down-<old>-<new>` shuts it down
on the old one. Where the old egress becomes a reflector (0 to 4 egresses per size), the move also
takes eBGP off the reflector, a common goal of such a redesign. The property is that of the scaling
experiment: every router reaches every prefix, moved ones included, in every intermediate
configuration. The instance has the session updates of `fm2mcrr` plus two updates per egress.

**What can go wrong.** Not every order is safe, and each failure mode below is a rule the tool
derives. Take the 100-router instance. `r11`'s session moves to `r8`; in the target both are
clients of the reflector `r0`, and `r7` is another reflector.

1. *eBGP alone.* Shutting the old session before the new one is up withdraws the prefix from the
   whole network: `up-r8-r11` before `down-r11-r8`.
2. *iBGP alone*, as in `fm2*rr`. A router loses a prefix when its mesh session to the egress is
   removed before the reflector path that replaces it exists.
3. *The two together.* After the move the prefix enters the network at `r8`, a router that
   announced nothing before. `r7` can then learn it from `r8` over their mesh session, or from `r0`
   once `r8` is `r0`'s client. `r0` reflects only client-learned routes to other reflectors, so
   `r8`'s route reaches `r7` through `r0` only after that. Rule: one of `rr-r0-r8` before the last
   of `rm-r7-r8`, `down-r11-r8` (reachability `r7 -> p-r11`).
   In `fm2mcrr` nothing constrains `rm-r7-r8`, because `r8` announces nothing. The move also
   relaxes rules: `fm2mcrr` requires `rr-r0-r11` before `rm-r7-r11`, but here bringing up the
   session at `r8` first is an alternative (one of `rr-r0-r11`, `up-r8-r11` before the last of
   `rm-r7-r11`).

The third kind is most of the rules, and it is why the two migrations cannot be planned
separately. The test-kit example `rehome_plans` shows this on operator-style plans. It draws a
random order of the routers and migrates their sessions in maintenance windows, one router after
the other: each session update falls in the window of the first of its two routers, client sessions
before removals. That plan is then repaired into the closest order that satisfies every `fm2mcrr`
rule, so it is safe for the egress routers as they are before the move. Finally it is combined with
the eBGP moves, each make-before-break, one at a time. Checking an order is a linear pass over the
derived rules. The rules are exact, so an order is unsafe iff it breaks a rule; nothing is
simulated. 300 plans per size, seed 0:

| Routers | Rules: sessions only / eBGP only / both | iBGP plan, then the moves | Each move after its old edge router's window | The moves, then the iBGP plan | Each move at a random point |
|---|---|---|---|---|---|
| 100 | 1,567 / 10 / 3,172 (67% both) | 300 of 300 safe | 300 of 300 safe | 92 of 300 safe | 98 of 300 safe |
| 142 | 3,497 / 14 / 7,022 (67% both) | 300 of 300 safe | 300 of 300 safe | 300 of 300 safe | 300 of 300 safe |
| 200 | 6,819 / 20 / 13,733 (67% both) | 300 of 300 safe | 300 of 300 safe | 4 of 300 safe | 5 of 300 safe |
| 320 | 18,143 / 32 / 36,389 (67% both) | 300 of 300 safe | 300 of 300 safe | 0 of 300 safe | 0 of 300 safe |
| 450 | 37,302 / 45 / 74,725 (67% both) | 300 of 300 safe | 300 of 300 safe | 0 of 300 safe | 0 of 300 safe |
| 640 | 74,493 / 64 / 149,297 (67% both) | 300 of 300 safe | 300 of 300 safe | 0 of 300 safe | 0 of 300 safe |
| 775 | 109,803 / 77 / 219,921 (67% both) | 300 of 300 safe | 300 of 300 safe | 0 of 300 safe | 0 of 300 safe |
| 1,000 | 185,296 / 100 / 371,187 (67% both) | 300 of 300 safe | 300 of 300 safe | 0 of 300 safe | 0 of 300 safe |

Every iBGP plan in the table is safe for the routes where they enter the network today. Moving the
circuits first, or at times the carriers set, breaks about two thirds of them at 100 routers, all but
four or five at 200, and every one from 320 routers up. The rule broken can only be of the third
kind: the iBGP plan satisfies every session rule by construction, and the moves every eBGP rule. In
the first failing plan of each size it is the pattern of the example above: a new edge router whose
mesh sessions are removed before it is a client of its reflector. At 142 routers every plan
survived. There the `fm2mcrr` rules that keep the
egress prefixes reaching each new edge router happened to attach it to its reflector early enough,
but nothing in those rules requires it. Two combinations were safe in every plan drawn. The whole
iBGP migration first is safe by construction: the moves then happen in the target design. Each move
right after the window that migrates its old edge router was also safe in every plan: the old
edge's mesh sessions go late in a repaired plan, by which time most client sessions are up. That is
a property of these instances, not a guarantee. Shutting the old session
before bringing up the new one is unsafe at every size, whatever the iBGP plan.

**Time.** `scripts/rehome.sh` runs the sizes of the scaling table (`ba:<n>:3`, seed 0, best of five
runs; engine and whole run as defined at the top of this section). The last two columns are
`fm2mcrr` on the same seed: the same instance without the eBGP moves.

| Routers | Updates (eBGP) | Rules | Levels | Engine | Whole run | `fm2mcrr`: engine | `fm2mcrr`: rules |
|---|---|---|---|---|---|---|---|
| 100 | 4,960 (20) | 4,749 | 2 | 6.2 ms | 17 ms | 2.4 ms | 1,412 |
| 142 | 10,018 (28) | 10,533 | 2 | 11 ms | 27 ms | 4.0 ms | 3,258 |
| 200 | 19,895 (40) | 20,572 | 2 | 17 ms | 35 ms | 6.8 ms | 5,776 |
| 320 | 50,984 (64) | 54,564 | 2 | 41 ms | 74 ms | 13 ms | 16,655 |
| 450 | 100,884 (90) | 112,072 | 2 | 96 ms | 161 ms | 26 ms | 34,225 |
| 640 | 204,112 (128) | 223,854 | 2 | 188 ms | 310 ms | 62 ms | 66,112 |
| 775 | 299,376 (154) | 329,801 | 2 | 283 ms | 479 ms | 86 ms | 98,700 |
| 1,000 | 498,475 (200) | 556,583 | 2 | 526 ms | 919 ms | 174 ms | 155,907 |

Every run returns an order in two levels. Level 0 brings up every client session and every new eBGP
session; level 1 removes every mesh session and shuts every old eBGP session. That is make before
break. With reachability as the only property it is the deepest structure possible: reachability is
monotone in sessions and routes in this model, so a rule always puts an addition before a removal.
The orders are still far from arbitrary, as the plans above show. The eBGP moves add 0.04% to the
updates but triple the work. At 1,000 routers the violations have 918,057 cubes against 271,387 in
`fm2mcrr`: each of the 100,000 property instances now has a prefix with two announcers, the old
and the new edge, and its violation is the conjunction of "no route from either". The phases of
that run: reading and building the model 0.40 s, symbolic execution and covers
0.29 s, normalizing the rules 0.19 s, levels and the final check 0.05 s (phase times of one `--stats`
run). As a check outside the tool, the order of the 100-router instance was walked concretely (table
in [Tests](#tests)): no violation among 4,961,000 property checks.

### Small topologies, all nine scenarios

`scripts/sweep.sh`, seed 0: updates, rules and engine time. Every run returns an order.

| Scenario | `abilene` | `ring:12` | `grid:5x5` | `ba:50:2` | `ba:100:3` |
|---|---|---|---|---|---|
| `fm2scrr` | 55 updates; 9 rules; 1.8 ms | 66 updates; 19 rules; 1.2 ms | 300 updates; 45 rules; 1.2 ms | 1,225 updates; 230 rules; 1.6 ms | 4,950 updates; 846 rules; 2.6 ms |
| `scrr2fm` | 55 updates; 9 rules; 1.7 ms | 66 updates; 19 rules; 1.4 ms | 300 updates; 45 rules; 1.4 ms | 1,225 updates; 230 rules; 1.2 ms | 4,950 updates; 846 rules; 3.8 ms |
| `fm2mcrr` | 54 updates; 13 rules; 1.4 ms | 65 updates; 29 rules; 1.5 ms | 299 updates; 66 rules; 1.1 ms | 1,224 updates; 332 rules; 2.3 ms | 4,940 updates; 1,412 rules; 2.8 ms |
| `mcrr2fm` | 54 updates; 13 rules; 1.2 ms | 65 updates; 29 rules; 1.8 ms | 299 updates; 66 rules; 1.8 ms | 1,224 updates; 332 rules; 2.2 ms | 4,940 updates; 1,412 rules; 2.1 ms |
| `fm2msrr` | 59 updates; 13 rules; 1.6 ms | 67 updates; 29 rules; 1.5 ms | 304 updates; 66 rules; 1.2 ms | 1,254 updates; 332 rules; 1.8 ms | 5,106 updates; 1,412 rules; 2.5 ms |
| `double-igp` | 14 updates; 0 rules; 0.8 ms | 12 updates; 142 rules; 3.1 ms | 40 updates; 201 rules; 9.8 ms | 97 updates; 3 rules; 2.0 ms | 294 updates; 9 rules; 1.8 ms |
| `halve-igp` | 14 updates; 0 rules; 1.2 ms | 12 updates; 142 rules; 4.0 ms | 40 updates; 201 rules; 6.0 ms | 97 updates; 3 rules; 1.6 ms | 294 updates; 9 rules; 1.9 ms |
| `acquisition` | 35 updates; 16 rules; 1.5 ms | 38 updates; 19 rules; 1.6 ms | 170 updates; 50 rules; 1.0 ms | 758 updates; 175 rules; 2.3 ms | 3,684 updates; 715 rules; 4.7 ms |
| `split` | 35 updates; 16 rules; 0.8 ms | 38 updates; 19 rules; 1.3 ms | 170 updates; 50 rules; 0.9 ms | 758 updates; 175 rules; 2.1 ms | 3,684 updates; 715 rules; 3.4 ms |

With seed 1 (`SEED=1 scripts/sweep.sh`) the BGP rows look the same (0.6 ms to 4.3 ms). Two IGP cells
differ and are worth knowing. On `grid:5x5` both IGP scenarios have cyclic stringent rules, and the
fallback finds the order (42 rules, 4 levels; exit code 4 with `--no-fallback`). On `ba:100:3` they
take 0.39 s and 0.35 s (4,137 distance labels over all rounds, a peak of 962,341 BDD nodes, 78 MB;
245 rules in 5 levels) where seed 0 takes 1.8 ms (490 labels, 1,185 nodes, 9 rules in 2 levels).
Each of these instances has a single waypoint flow. With the code before the changes of the next
section the first of the two runs on `ba:100:3` takes 14 s, with a peak of 18.3 million nodes.

### IGP scenarios

Weight changes are where the symbolic execution works hardest: the guard of a distance label is a
function of every weight on the path, and the rules of one waypoint flow can number hundreds of
thousands.

**Generated inputs.** `scripts/igp.sh` runs `double-igp` and `halve-igp` on two power-law
topologies with 1 to 50 waypoint flows and counts the inputs that are decided (an order, or the
proof that no safe order exists) within 60 s and the default budgets, on 4 threads. "Before" is the
code before the four techniques below (`CURSOR=<that binary> scripts/igp.sh`). A time is the sum
over the inputs that both builds decide:

| Topology | Scenario | Flows | Inputs | Decided before | Decided now | Time before | Time now |
|---|---|---|---|---|---|---|---|
| `ba:50:2` | `double-igp` | 10 | 10 | 10 | 10 | 9.6 s | 1.2 s |
| | | 20 | 10 | 10 | 10 | 11.5 s | 1.3 s |
| | | 50 | 10 | 10 | 10 | 36.2 s | 4.8 s |
| | `halve-igp` | 10 | 5 | 5 | 5 | 7.4 s | 0.5 s |
| | | 20 | 5 | 5 | 5 | 8.1 s | 0.6 s |
| | | 50 | 5 | 5 | 5 | 21.2 s | 2.0 s |
| `ba:100:3` | `double-igp` | 1 | 10 | 8 | 9 | 16.4 s | 1.2 s |
| | | 5 | 10 | 4 | 6 | 79.5 s | 1.1 s |
| | | 10 | 10 | 3 | 4 | 45.4 s | 2.8 s |
| | | 20 | 10 | 0 | 2 | | |
| | `halve-igp` | 5 | 5 | 3 | 4 | 70.8 s | 1.0 s |
| | | 20 | 5 | 0 | 1 | | |

On `ba:50:2` both builds decide all 45 inputs, in 10.4 s instead of 94.0 s in total. On `ba:100:3`
26 of the 50 inputs are decided instead of 18: the 18 that both decide take 6.2 s instead of 212 s,
and the 8 new ones take 2.2 s to 37 s each. No input that was decided before is undecided now. Six
inputs of less than 0.1 s take longer than before, by at most 14 ms. Of the 71 decided inputs 65 get
an order and 6 the proof that there is none. Before, 5 of the undecided inputs exceeded the node
budget and 27 ran into the time limit.

The other 24 inputs on `ba:100:3`, each run again with a limit of 300 s:

| Outcome with the default budgets | Inputs |
|---|---|
| The violation of one flow has more than 100,000 cubes (`--max-cubes`) | 12: 8 within 49 s, 4 after 90 s to 102 s |
| A run exceeds the node budget (`--max-nodes`) | 12, after 25 s to 117 s |

With `--max-cubes 1000000` four of the first twelve complete (4.3 s to 17 s; 222,661 to 288,236
rules in 12 to 28 levels), six have a violation with more than a million cubes, and two then exceed
the node budget. What is left undecided is limited by the size of its answer, the rules of a single
flow, more than by the analysis (see Limits).

The four techniques, each with its switch:

- **Boundary order** (`--igp-order first-use` switches it off). A run towards given sources
  allocates the variables of the updates it can meet before it starts, in the order of a sweep
  across the corridor from the destination.
- **Refinement of the update set** (`--no-igp-refine`). A run first gives no update a variable:
  every link that an update changes is fixed at its smallest weight. The updates on the links that
  the forwarding paths of its sources use then get variables and the run is repeated, until the
  paths of a round use no fixed link. The result of that round is exact.
- **Weight order of the extraction** (`--cover-order same`). The cover of a violation is extracted
  in a manager of its own. A violation of at least 1,024 nodes is first rebuilt in the order of
  decreasing variable weight, and the rebuild is used when it stays small.
- **Truth-table covers** (`--no-small-covers`). The cover of a violation over at most six updates
  is computed on a 64-bit truth table. This one is for the BGP scenarios, where the violations are
  that small ("What the main techniques bought").

The whole run and the largest BDD manager of a task, with one of the first three switched off
(`double-igp` on `ba:100:3`, single runs in one session):

| Flows, seed | Default | `--igp-order first-use` | `--no-igp-refine` | `--cover-order same` |
|---|---|---|---|---|
| 1, seed 1 | 0.34 s; 0.96 million nodes | 15.7 s; 16.2 million | 1.00 s; 2.5 million | 0.45 s; 0.96 million |
| 5, seed 0 | 0.31 s; 0.34 million | 12.8 s; 13.8 million | 2.73 s; 5.0 million | 0.23 s; 0.30 million |
| 5, seed 4 | 16.5 s; 12.1 million | 88.7 s; 32.4 million | 24.5 s; 44.6 million | 25.7 s; 12.1 million |
| 10, seed 0 | 2.36 s; 2.8 million | 12.3 s; 13.8 million | 2.36 s; 5.0 million | 4.85 s; 2.8 million |
| 20, seed 0 | 2.91 s; 2.8 million | 48.9 s; 61.5 million | 2.06 s; 2.7 million | 5.89 s; 2.8 million |

The boundary order is the largest gain on each of these inputs. The other two are not gains
everywhere: the rounds of a refined run cost time when the final update set is most of the corridor
anyway (20 flows, seed 0), and a rebuild that turns out not to be needed costs a little (5 flows,
seed 0). A peak can lie above the budget of 33.5 million nodes because the budget counts live
nodes: a manager is collected when it reaches the budget, and no manager grows past twice the
budget.

**Stress test.** `cargo run -p cursor-testkit --release --example igp_stress` doubles every link
weight of a random sparse network (a spanning tree plus chords) or a grid and asks for five
waypoint flows. One thread, weights drawn from 1 to 100, default budgets (the example is a separate
binary and uses the system allocator; it runs the level-based synthesis only, without the
fallback). The last column is the code before the four techniques, in the same session:

| Network | Updates | Outcome | Time | Labels | Peak BDD nodes | Cubes | Before |
|---|---|---|---|---|---|---|---|
| grid, 6 by 6 | 60 | cyclic stringent rules | 31 ms | 6,465 | 58,231 | 694 | 33 ms; peak 95,141 |
| grid, 8 by 8 | 112 | over the node budget | 60 s | | | | over the node budget after 85 s |
| grid, 10 by 10 | 180 | one violation has more than 100,000 cubes | 7.6 s | | | | over the node budget after 98 s |
| grid, 16 by 16 | 480 | over the node budget | 156 s | | | | over the node budget after 84 s |
| sparse, 200 routers, 20 chords | 219 | cyclic stringent rules | 70 ms | 3,653 | 230,303 | 2,018 | 0.34 s; peak 750,719 |
| sparse, 1,000 routers, 100 chords | 1,099 | an order in 3 levels | 0.26 s | 24,043 | 401,872 | 2,105 | 2.27 s; peak 2,594,295 |
| sparse, 5,000 routers, 500 chords | 5,499 | over the node budget | 35 s | | | | over the node budget after 57 s |
| sparse, 5,000 routers, 50 chords | 5,049 | an order in 2 levels | 5.9 ms | 3,642 | 2,173 | 1 | 13 ms; peak 15,854 |

Labels are counted over all rounds of a refined run. A run that ends over the node budget can take
longer to say so than before (the 16 by 16 grid: 156 s against 84 s), because the rounds before the
failing one are run first.

### The fallback on the A-B rules

The stringent form of a rule (every update of `N` before every update of `P`) is stronger than the
rule itself (some update of `N` before the last update of `P`), so the stringent rules can be cyclic
although a safe order exists. The paper's fallback then solves the A-B rules directly: with `x_u`
the position of update `u`, every rule becomes the disjunction of `x_u < x_w` over `u` in `N` and
`w` in `P`, and an SMT solver finds positions or proves that there are none. The rules are exact (a
state violates a property iff it violates a rule), so "no positions" means that no order of the
updates is safe.

`cursor synth` does this in steps, each of which is exact: none loses an order, none accepts a
wrong one. Steps 4 and 5 are the solver search (`--fallback-search solver`, the paper's SMT
fallback); by default the learn search below takes their place, and a component reaches them only
after 1,000 dead ends.

| Step | What it does |
|---|---|
| 1. Stringent rules | The level-based synthesis. When it succeeds nothing below runs. |
| 2. Settle by the stringent rules | The strongly connected components of the stringent graph are put in topological order. Updates outside a cyclic component keep the order the stringent rules give them. A rule with an update outside its component is satisfied by the order of the components alone, whatever happens inside. Only rules that lie inside one cyclic component remain; without the settled rules a component often falls apart, so the step is repeated inside it, and updates that no remaining rule holds back are taken off its ends. |
| 3. Greedy order | Inside a remaining component an order is built one update at a time, taking only updates that cannot complete the `P` side of an unsatisfied rule. If it reaches the end, the order satisfies every rule by construction and no solver runs. |
| 4. Rules on demand | Otherwise the solver starts with no rule at all. The candidate order (from step 3) is checked against every rule of the component; the eight smallest violated rules are handed to the solver, its answer is the next candidate, and so on. It ends when a candidate violates no rule, or when the rules handed over have no order on their own. Then the component has none, and those rules, shrunk to a minimal set, are the explanation. |
| 5. Compact constraints | One Boolean per distinct pair "u before w", shared by every rule that has the pair; the theory is that the chosen pairs form no cycle. A rule with many pairs gets a hub node instead (`|N| + |P|` Booleans in place of `|N| * |P|`). |
| 6. One sequence | The components in their topological order, each cyclic one replaced by the order found for it. Levels are derived from that order, and the complete sequence is checked against every rule, always. |

**Measured.** `scripts/fallback.sh` generates inputs, runs `cursor synth --fallback-search solver`
on each (the solver search, the default when these tables were measured; 4 threads, default
budgets, at most 60 s) and counts them by what settled them. As a reference it gives the
plain formula of every rule set that reached the fallback (`--smt2`) to Z3 5.5.0, with the same time
limit, and fails if a verdict differs.

IGP scenarios: `double-igp` with 1 to 50 waypoint flows, 20 seeds per cell on Abilene and `ba:50:2`
and 10 on `ba:100:3`. An input with cyclic stringent rules is counted under the step that settled
it:

| Topology | Flows | Inputs | Stringent rules acyclic | Decomposition | Greedy order | Solver | No safe order | Not analysed |
|---|---|---|---|---|---|---|---|---|
| Abilene | 1 | 20 | 20 | 0 | 0 | 0 | 0 | 0 |
|  | 5 | 20 | 6 | 13 | 1 | 0 | 0 | 0 |
|  | 10 | 20 | 1 | 13 | 4 | 0 | 2 | 0 |
|  | 20 | 20 | 0 | 10 | 6 | 0 | 4 | 0 |
|  | 50 | 20 | 0 | 2 | 3 | 0 | 15 | 0 |
| `ba:50:2` | 1 | 20 | 14 | 6 | 0 | 0 | 0 | 0 |
|  | 5 | 20 | 9 | 11 | 0 | 0 | 0 | 0 |
|  | 10 | 20 | 0 | 19 | 1 | 0 | 0 | 0 |
|  | 20 | 20 | 0 | 12 | 7 | 1 | 0 | 0 |
|  | 50 | 20 | 0 | 0 | 5 | 8 | 7 | 0 |
| `ba:100:3` | 1 | 10 | 5 | 4 | 0 | 0 | 0 | 1 |
|  | 5 | 10 | 0 | 6 | 0 | 0 | 0 | 4 |
|  | 10 | 10 | 0 | 3 | 1 | 0 | 0 | 6 |
|  | 20 | 10 | 0 | 1 | 1 | 0 | 0 | 8 |
|  | 50 | 10 | 0 | 0 | 1 | 0 | 1 | 8 |

"Not analysed" means that the analysis stopped before there was a rule set, over a budget or over
the time limit (see "IGP scenarios" above). It says nothing about the fallback, whose own conflict
budget was never reached.

What each step leaves, summed over the inputs of a cell on which the fallback ran:

| Topology | Flows | Fallback ran on | Updates; rules | In cyclic components | Handed to the solver | Conflicts | Longest fallback | Median synthesis | Z3, longest |
|---|---|---|---|---|---|---|---|---|---|
| Abilene | 5 | 14 | 176; 769 | 14; 244 | 0; 0 | 0 | 0.4 ms | 3.6 ms | 34 ms |
|  | 10 | 19 | 251; 1,249 | 55; 599 | 22; 79 | 153 | 11 ms | 4.0 ms | 39 ms |
|  | 20 | 20 | 267; 1,617 | 104; 972 | 47; 124 | 33 | 3.2 ms | 4.4 ms | 30 ms |
|  | 50 | 20 | 273; 1,748 | 188; 1,464 | 136; 278 | 56 | 1.1 ms | 6.6 ms | 39 ms |
| `ba:50:2` | 1 | 6 | 184; 6,138 | 0; 0 | 0; 0 | 0 | 4.0 ms | 2.0 ms | 342 ms |
|  | 5 | 11 | 606; 23,081 | 0; 0 | 0; 0 | 0 | 6.7 ms | 23 ms | 988 ms |
|  | 10 | 20 | 1,267; 74,441 | 48; 2,408 | 0; 0 | 0 | 19 ms | 109 ms | 3.26 s |
|  | 20 | 20 | 1,521; 126,945 | 310; 32,711 | 19; 33 | 1 | 51 ms | 162 ms | 3.35 s |
|  | 50 | 20 | 1,786; 298,158 | 1,117; 230,145 | 518; 1,154 | 331 | 224 ms | 503 ms | 5.62 s |
| `ba:100:3` | 1 | 4 | 202; 8,250 | 0; 0 | 0; 0 | 0 | 5.9 ms | 46 ms | 623 ms |
|  | 5 | 6 | 590; 84,493 | 0; 0 | 0; 0 | 0 | 58 ms | 393 ms | 6.72 s |
|  | 10 | 4 | 502; 33,894 | 25; 624 | 0; 0 | 0 | 17 ms | 1.24 s | 1.34 s |
|  | 20 | 2 | 342; 85,702 | 70; 5,480 | 0; 0 | 0 | 59 ms | 15.6 s | 9.19 s |
|  | 50 | 2 | 417; 98,344 | 197; 16,629 | 40; 42 | 85 | 84 ms | 17.7 s | 8.65 s |

"Updates; rules" are the updates that occur in a rule and the rules, "in cyclic components" is what
step 2 leaves, and "handed to the solver" is what steps 3 and 4 let through. The median synthesis
time is the whole engine call of an input, analysis included, and "Z3, longest" is its longest run
on a plain formula of the cell, reading the formula included. On `ba:50:2` with 50 flows the 20
rule sets hold 298,158 rules. 230,145 of them lie in cyclic components. The solver is given 1,154
and needs 331 conflicts in total, for 8 orders and 7 proofs that there is none.

`halve-igp` starts from the doubled weights, so each of its inputs is the mirror image of the
`double-igp` input with the same seed: the same rules with their two sides exchanged (compared
rule by rule on four pairs of inputs), and the reverse of a safe order of one is a safe order of
the other. Its table has the same counts of acyclic inputs, decompositions, proofs and inputs not
analysed in every cell. The greedy order and the solver exchange an input or two in four cells
(Abilene with 20 flows: 4 and 2 in place of 6 and 0; Abilene with 50: 2 and 1 in place of 3 and 0;
`ba:50:2` with 20: 8 and 0 in place of 7 and 1; `ba:100:3` with 20: 0 and 1 in place of 1 and 0):
the greedy order is built front to back, so the mirror image is a different problem for it.

BGP scenarios: the seven scenarios with their reachability properties, with `--primary-prefix`, and
with `--primary-prefix --waypoints-only` (`acquisition` and `split` take no primary prefix), on
Abilene, `ba:100:3` and `ba:200:3` with 20 seeds and on `ba:450:3` and `ba:1000:3` with 5: 1,190
inputs. The stringent rules are acyclic on 1,159 of them. The fallback runs on 27, all of them
`fm2msrr --primary-prefix --waypoints-only`, and the decomposition settles every one, so the solver
is not called:

| Topology | Inputs | Stringent rules acyclic | Decomposition | Not analysed | Updates; rules | Longest fallback | Median synthesis | Z3, longest |
|---|---|---|---|---|---|---|---|---|
| `ba:100:3` | 20 | 13 | 7 | 0 | 1,806; 6,304 | 1.6 ms | 7.5 ms | 180 ms |
| `ba:200:3` | 20 | 5 | 15 | 0 | 10,982; 119,938 | 23 ms | 77 ms | 3.19 s |
| `ba:450:3` | 5 | 1 | 4 | 0 | 6,730; 64,060 | 29 ms | 1.73 s | 4.44 s |
| `ba:1000:3` | 5 | 0 | 1 | 4 | 2,599; 18,992 | 30 ms | 1.76 s | 1.60 s |

The four inputs that are not analysed exceed the node budget in the BGP task of the primary prefix,
after 14 s to 21 s.

Over the 1,690 inputs of both groups, `halve-igp` included, the fallback ran on 363. It found an
order for 305 (227 by the decomposition alone, 57 by the greedy order, 21 by the solver) and proved
for 58 that there is none. Of the 1,898,952 rules of these inputs 582,538 lie in cyclic components and 3,386 were handed
to the solver, at most 316 for one input; the solver needed 1,179 conflicts in total and at most
248 for one input. The fallback took 2.4 s in total and at most 0.22 s on one input. Z3 took 174 s
in total on the plain formulas and at most 11.3 s on one, and agrees with the fallback on every
one of the 363 inputs.

#### One dependency graph after another: the learn search (`--fallback-search learn`, the default)

The stringent graph keeps every edge of a rule: from each update of `N` to each update of `P`. The
rule itself needs only one of them: some update of `N` before the last update of `P`, that is, one
edge `a -> b` (`a` in `N`, `b` in `P`) that the order respects. A graph that keeps one such edge per
rule and has no cycle therefore gives a safe order (any of its topological orders), and every safe
order respects such a graph. By default (`--fallback-search learn`) the fallback searches for one
without a solver, the way the level-based synthesis orders the stringent graph, with Kahn's
algorithm, and learns from every candidate that fails which edges to try next:

1. **Kahn's loop on the A-B rules.** Updates are applied one at a time. An update is *blocked*
   while it is the last unapplied update of the `P` side of a rule none of whose `N` updates is
   applied: applying it would break that rule. Any other update may come next: the first one in
   the last full order tried (at first the greedy order of step 3 above). With stringent rules an
   update waits for all of its predecessors, and the loop gets stuck on a cycle; with A-B rules a
   blocked update waits for any one update of the blocking rule's `N`.
2. **Rules only where needed.** The loop starts where the greedy order got stuck, and only the
   rules that blocked it take part. When every update is applied, the order is checked against the
   other rules; the rules it breaks join the loop (at most 8 at a time, as the solver of step 4
   adds them), and the loop goes back to just before the update at which the first of them
   breaks. A check looks only at the rules that the new order can break: each rule is watched by
   one pair of its updates that the last order had in the right order (at first, the pair with
   which the greedy order satisfied it), and keeps holding while that pair does.
3. **A dead end and its knot.** When every update left is blocked, the search looks for the
   earliest point of the order so far after which this was certain, and there gives each update
   that was doomed one blocking rule (the one with the fewest `P` updates). In the graph of "`u`
   waits for `a`" (an edge to each `a` in the blocking rule's `N`) every such update waits for
   another, so some strongly connected component waits for nothing outside itself: a *knot*.
   Deadlock detection draws the same line: requests that need all of their resources deadlock on
   a cycle, requests that need any one of them on a knot.
4. **A new A-B rule.** From a knot `K` the search learns the rule "one of `K` before the last of
   `B`", where `B` collects the other `P` updates of the knot's blocking rules, all of them already
   applied at that point. Every safe order satisfies it (the first update of `K` in a safe order
   comes before an update of `B`; docs/design.md, section 5), and the order so far breaks it. In
   graph terms the learnt rule is the next set of edges to try: one edge from the knot into `B`.
   The loop goes back to just after the second latest update of `B`, where the new rule blocks the
   latest one (as a CDCL solver backjumps to where its learnt clause applies), and from there puts
   first the updates that satisfy the most learnt rules. After 64 dead ends (more on a large
   component) it also runs on the mirror image of the rules, which builds the order from its last
   update, and the two take turns.
5. **The proof.** If a knot's `B` is empty, its updates wait for nothing that is applied: whichever
   of them comes first in an order breaks its rule, so no safe order exists. The rules behind the
   knot (learnt rules replaced by the rules they were learnt from) are the explanation, shrunk to
   a minimal set as before.

The loop never builds an order that breaks a rule taking part in it, and each dead end adds a rule
that the order so far breaks, so it never gets there again; there are finitely many orders and
rules, so the loop ends, with an order (checked against every rule, as always) or with a proof:
the search is exact on its own. Every fact it learns is itself an A-B rule over update names.
Deciding whether a safe order exists is NP-complete ("`a` lies between `b` and `c`" is two A-B
rules, which encode Betweenness), so every exact search is exponential in the worst case; after
1,000 dead ends in one component (`--max-dead-ends`) the component goes to the solver of step 4 (a
hand-over). The other search, `--fallback-search solver`, is the solver of steps 4 and 5; its
CDCL search does the same work in other terms (a decision chooses an edge, a conflict is a cycle
among the chosen edges, a learnt clause says that some edges cannot all be chosen), but what it
learns is a clause over edge variables, not a rule.

**Graphs explored before the order.** The dependency graphs on all updates that the fallback
builds, in sequence, are: the stringent graph (cyclic on every input here); the decomposed graph,
when step 2 settled any rule (rules satisfied by the order of the components keep only their edges
between components); then the candidate orders: the first, and one more after every dead end that
is neither the proof nor the last one allowed, after every full order that breaks a rule not yet
in the loop, and for the first order of the mirror image. An input settled by the decomposition
explores 2 graphs, one settled by the first greedy order 2 or 3. Under the solver search each
solver round that returns an order is a candidate. `--stats` writes the counts to
`stats.fallback` (`graphs`, `decomposed`, `candidates`) under either search, and `--summary` adds
a line with them when `--fallback-search` is given.

**Measured.** `python3 eval/eval.py learn` runs every input of the corpus whose stringent rules are
cyclic under both searches: 2,834 of its 29,282 inputs, all generated by `cursor gen` (`double-igp`
and `halve-igp` with 1 to 50 waypoint flows on Abilene, power-law and Topology Zoo topologies, and
`fm2msrr --primary-prefix --waypoints-only`). The two searches agree on every verdict, and each
verdict is the corpus run's. The dependency graphs explored before the order, or before the proof
that there is none, the stringent graph included, by what settled the input under the learn
search:

| Outcome | Inputs | 2 graphs | 3 | 4 | 5 to 10 | 11 to 100 | Over 100 | Median | Max | Solver search: median | Max |
|---|---|---|---|---|---|---|---|---|---|---|---|
| Order by the decomposition | 1,920 | 1,920 | 0 | 0 | 0 | 0 | 0 | 2 | 2 | 2 | 2 |
| Order by the first greedy order | 651 | 63 | 588 | 0 | 0 | 0 | 0 | 3 | 3 | 3 | 3 |
| Order after learning | 63 | 0 | 0 | 3 | 29 | 23 | 8 | 10 | 427 | 9 | 63 |
| No safe order | 200 | 21 | 75 | 0 | 41 | 54 | 9 | 5 | 339 | 5 | 15 |
| All | 2,834 | 2,004 | 663 | 3 | 70 | 77 | 17 | 2 | 427 | 2 | 63 |

The 2,571 inputs that the decomposition or the first greedy order settles get the same order from
both searches: the search for another graph starts at the first dead end. The learn search settles
all 63 inputs that reach the solver under the solver search by learning, 17 of them after one
dead end, and hands none to the solver: it needs at most 389 dead ends (`halve-igp` on `ba:50:2`,
50 flows, seed 14, which also explores the most graphs, 427). The 200 proofs that no order exists
take a median of 5 graphs and at most 339 (`halve-igp` on Ans, 20 flows, seed 1). The work and time
of the inputs that need a dead end:

| Outcome | Inputs | Dead ends: median | Max | Solver search, conflicts: median | Max | Fallback: median | Max | Solver search: median | Max |
|---|---|---|---|---|---|---|---|---|---|
| Order after learning | 63 | 4 | 389 | 0 | 248 | 0.35 ms | 32 ms | 0.46 ms | 68 ms |
| No safe order | 200 | 2 | 316 | 2 | 350 | 0.10 ms | 9.3 ms | 0.22 ms | 36 ms |

Fallback times are `cursor synth`'s own measurement (`--summary`), one run each. The learn
search's order differs from the solver search's on 54 inputs; each was walked concretely, every
configuration along it with every property checked, and none passes through an unsafe state (five
of them walked backwards, as a control, do). Both searches shrink their proofs to minimal sets of
conflicting rules, of a median of 6 rules each; the learn search's set is smaller on 22 inputs,
the same size on 142 and larger on 36 (at most 31 rules, against 27): deletion keeps a minimal
subset of the rules it starts from, the rules behind the last knot or the rules handed to the
solver.

The ranking of step 4 matters where many dead ends are needed. On the 263 inputs on which the two
rankings can differ (those that need a dead end), counting a learnt rule like any other rule needs
6,305 dead ends on the 63 inputs with an order and hands four of them over to the solver
(`double-igp` and `halve-igp`, on Ntelos with 20 flows and seed 0 and on `ba:50:2` with 50 flows and
seed 14), and learnt rules first needs 2,219 and hands none over (0.36 s and 0.17 s in all, single
runs in one process); learnt rules first needs fewer dead ends on 43 of them, as many on 17 and more
on 3. On the 200 inputs without an order the gap is smaller (3,819 and 3,015 dead ends, 0.15 s and
0.12 s; fewer on 50, as many on 134 and more on 16): a proof has to rule out every order, and the
ranking only changes which order is tried first.

**The default.** The plan was to make the learn search the default if it agreed on every verdict,
never handed over and stayed within about 1 s per input. Its first version agreed on every verdict
but handed two inputs over, after 39.7 s and 27.3 s, which the solver search settles in 0.20 s and
0.11 s, and took more than 1 s on six inputs: each of its dead ends ran Kahn's loop again over
every rule of the component, from the empty state (26 to 39 ms a pass on the slowest inputs, with
41,660 to 71,951 rules in the component). The current version meets all three conditions on these
inputs: it agrees on every verdict, hands nothing over and takes at most 32 ms on an input, against
at most 68 ms for the solver search. Over the 263 inputs that need a dead end its fallback takes
0.34 s, against 0.72 s with the solver search, and is faster on 208 of them (single runs here; the
medians of three rounds are in "The two searches timed side by side", below). The learn search is
therefore the default now, and `--fallback-search solver` gives the solver search, the paper's SMT
fallback. Outside the corpus the three conditions do not hold everywhere: on the Clos refresh the
learn search hands every fabric of 32 pods or more over to the solver and is slower on most of
them (Results, "A data-center change"). The tables of this README that name no search were
measured with the solver search, the default then. `scripts/fallback.sh` and `scripts/clos.sh`
pass `--fallback-search solver`, and so does `eval/eval.py` in the experiments that name no
search; the inputs of `scripts/sweep.sh`, `scripts/scale.sh` and `scripts/rehome.sh` reach no
search, and those of `scripts/igp.sh` get the same verdicts under both.

**The whole corpus under the learn search.** `python3 eval/eval.py corpus-learn` runs the corpus
again with `--fallback-search learn`, each input once, with the same budgets and the same limit of
60 s per input as the corpus run. It ran with the first version of the learn search, which went back
to the empty state after every dead end and ran Kahn's loop over every rule each time; the inputs
that the stringent rules, the decomposition or the first greedy order settle run the same code under
both versions, and the learn experiment above measures the current one on the 2,834 inputs with
cyclic stringent rules. It reruns the 28,802 inputs whose analysis gave rules there (19,200 of the
19,206 BGP inputs and 9,602 of the 10,076 IGP inputs) and, with `--undecided`, the 480 others, whose
analysis stopped before there were rules (*not analysed*, below). Every verdict is the corpus run's,
the stringent rules, the decomposition and the first greedy order settle the same inputs, and each
of the 2,834 inputs with cyclic stringent rules explores as many graphs, after as many dead ends, as
in the learn experiment run with the same version (`eval/results/learn.jsonl.gz` at commit
`26568f4`). The dependency graphs explored per input, the stringent graph included, so that 1 graph
means that the stringent rules gave the order and 2 graphs one graph after the stringent one:

| Inputs | All | Not analysed | 1 graph (stringent rules) | 2 graphs | 3 | 4 | 5 | 6 to 10 | 11 to 100 | 101 to 1,000 | Over 1,000 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| BGP | 19,206 | 6 | 19,172 | 28 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| IGP, 1 flow | 1,666 | 20 | 1,598 | 48 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| IGP, 2 flows | 1,666 | 42 | 1,492 | 130 | 2 | 0 | 0 | 0 | 0 | 0 | 0 |
| IGP, 3 flows | 1,666 | 68 | 1,364 | 222 | 12 | 0 | 0 | 0 | 0 | 0 | 0 |
| IGP, 5 flows | 1,666 | 86 | 1,082 | 440 | 53 | 3 | 0 | 1 | 1 | 0 | 0 |
| IGP, 10 flows | 1,666 | 112 | 754 | 597 | 177 | 9 | 1 | 6 | 8 | 2 | 0 |
| IGP, 20 flows | 1,666 | 146 | 506 | 526 | 387 | 34 | 14 | 17 | 30 | 5 | 1 |
| IGP, 50 flows | 80 | 0 | 0 | 13 | 34 | 6 | 4 | 11 | 9 | 2 | 1 |
| IGP, all flow counts | 10,076 | 474 | 6,796 | 1,976 | 665 | 52 | 19 | 35 | 48 | 9 | 2 |

The counts include the 200 IGP inputs with no safe order, with the graphs explored before the proof
(`eval/report.py` also splits the inputs by what settled them and lists every count). No BGP input
explores more than 2 graphs: the stringent rules order 19,172 of them and the decomposition the
other 28 (`fm2msrr` with waypoints only). Among the IGP inputs the stringent rules order fewer as
flows are added: 1,598 of the 1,646 analysed inputs with one flow, 754 of 1,554 with 10, 506 of
1,520 with 20 and none of the 80 with 50. Up to 3 flows no input explores more than 3 graphs; with
5 flows at most 12, with 10 at most 258, and with 20 and 50 the most are the two inputs that the
learn search hands to the solver (1,046 and 1,023 graphs).

*Not analysed* means that the analysis stopped before there were rules: the violation of one flow
has more than 100,000 cubes (`--max-cubes`), one task holds more than 33.5 million BDD nodes
(`--max-nodes`), or the run reaches the limit of 60 s. Such an input has no dependency graph, not
even the stringent one, never reaches the fallback and has no synthesis time. Run again, none of
the 480 gets rules here either:

| Corpus run | Inputs | Rerun: cube budget | Rerun: node budget | Rerun: time limit | Rerun: rules |
|---|---|---|---|---|---|
| BGP, node budget | 4 | 0 | 4 | 0 | 0 |
| BGP, time limit | 2 | 0 | 0 | 2 | 0 |
| IGP, cube budget | 130 | 111 | 0 | 19 | 0 |
| IGP, node budget | 67 | 0 | 17 | 50 | 0 |
| IGP, time limit | 277 | 0 | 0 | 277 | 0 |

Of the 69 inputs that hit the time limit here instead of a budget, 60 hit their budget in the
corpus run after 35 to 60 s, and this machine is slower on these inputs: the 132 that hit the same
budget in both runs take a median of 1.61 times as long here (1.30 to 2.42 on four in five). The
other 9, all `double-igp` on `ba:100:3`, hit their budget in the corpus run only after 60.5 to
164.5 s, past that run's limit of 60 s, which every other record of it keeps.

The synthesis time of every input whose analysis gave rules, against its number of updates
(`eval/plot.py`):

![Synthesis time against the number of updates: 19,200 BGP and 9,602 IGP inputs, learn search](eval/figures/f8_corpus_learn.png)

| Inputs | Count | Median | 90th percentile | Max | Over 1 s | Over 10 s | Over 60 s | Fallback, total | Time against the corpus run, median |
|---|---|---|---|---|---|---|---|---|---|
| BGP | 19,200 | 2.2 ms | 4.2 ms | 27.6 s | 15 | 2 | 0 | 224 ms | 1.76 |
| IGP, acyclic stringent rules | 6,796 | 2.1 ms | 7.0 ms | 20.6 s | 60 | 8 | 0 | - | 1.55 |
| IGP, cyclic stringent rules | 2,806 | 9.4 ms | 474 ms | 66.6 s | 218 | 37 | 2 | 120.8 s | 1.69 |

Times are `cursor synth`'s engine time (analysis, rules, order and check), one run per input. The
rerun ran on another machine than the corpus run, an Intel Xeon at 2.80 GHz with 4 cores (the corpus
run's were at 2.30 and 2.10 GHz, also with 4 cores), and a slower one on these inputs: the same
input took a median of 1.55 to 1.76 times as long, by family (last column, over the inputs that
took at least 10 ms in both runs), and between 1.1 and 2.6 times on four inputs in five (10th to
90th percentile). On inputs whose stringent rules give the order no fallback code runs, so their
ratio is the machine's alone. Compare the figure with the corpus run's times only through that
ratio.

Four inputs that the corpus run decided within 60 s went over the limit here; each ran once more
with the safety cap of 600 s and got the corpus run's outcome. Three of them spend about a minute
here in the analysis alone (33 to 41 s in the corpus run): `double-igp` and `halve-igp` on
`ba:100:3` with 2 flows (seed 9) and `double-igp` on UsSignal with 20 flows (seed 1). The fourth,
`double-igp` on `ba:50:2` with 50 flows (seed 13), is the slowest input here, 66.6 s, of which
51.5 s in the fallback: the learn search hands it to the solver after 1,000 dead ends (1,023
graphs), where the corpus run took 10.3 s in all with the solver search.

The fallback takes little time on most inputs with cyclic stringent rules: under 10 ms on 2,639 of
the 2,834 and under 100 ms on 2,800, and 121.0 s over all of them, 82.1 s of it on the two
hand-overs (the input above, and `halve-igp` on Ntelos with 20 flows, seed 0: 30.5 s). It takes
more than 1 s on 8 inputs, against at most 0.38 s with the solver search in the corpus run. Of the
47 inputs over 10 s, only three spend most of it in the fallback (the two hand-overs, and
`double-igp` on Geant2012 with 20 flows, seed 0: 15.5 s of 18.3 s); the others spend it in the
analysis, which the fallback does not change: the slowest BGP input (`fm2msrr` with waypoints only
on Kdl, 283,333 updates, 27.6 s) and the slowest IGP inputs with acyclic stringent rules (on
Cogentco, up to 20.6 s) never run it.

**Every experiment of the paper, by scenario.** `python3 eval/graphs.py` runs, with the current
learn search, the 29,282 inputs of the corpus (VII-B and VII-F), the 54 inputs of the scaling
experiment (`fm2msrr` on `ba:<n>:3` for every size of the scaling figure, three property sets and
seeds 0 to 2) that the corpus lacks (VII-C), 17 hardware refreshes of a Clos fabric (8 to 256 pods
with one spine swapped, 8 to 192 with `--spine-swaps 2`; VII-D) and `fm2mcrr-rehome` on `ba:<n>:3`
for 100 to 1,000 routers (VII-E): 29,361 inputs, each `cursor synth` run limited to 300 s, with the
default budgets. It deals them into 20 shards of about equal estimated time, so that each shard can
run on its own machine (`run --shard <i>`; `--part <j>/<n>` splits a shard further), and `report`
writes `eval/results/graphs/report.md`. The dependency graphs explored per input, the stringent
graph included:

| Scenario | All | Not analysed | 1 graph (stringent rules) | 2 graphs | 3 | 4 | 5 | 6 to 10 | 11 to 100 | 101 to 1,000 | Over 1,000 |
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

Every outcome of a corpus input is the corpus run's, and the limit of 300 s analyses none of the
480 inputs that the corpus run could not analyse in 60 s. The current learn search explores fewer
graphs on the IGP inputs than the first version above: at most 427 (`halve-igp` on `ba:50:2` with
50 flows, seed 14), and it hands no IGP input to the solver. Every input over 1,000 graphs is a
hardware refresh of 32 pods or more, which the learn search hands to the solver after 1,000 dead
ends (2,070 to 2,832 graphs, at most 72 s); with 8 and 16 pods it finds the order itself (31 to
712 graphs).

#### The two searches timed side by side (`eval/fallback_compare.py`)

`python3 eval/fallback_compare.py run` times both searches of the fallback on the same 2,834
corpus inputs with cyclic stringent rules: `--fallback-search solver`, the CDCL solver (the
paper's SMT fallback, built in), and `--fallback-search learn`, the graph-based search above. Each
input runs three rounds of both searches, the search that goes first alternating from round to
round; an input that reaches no search and has a run over 10 s gets one round (29 inputs, whose
synthesis is almost all analysis). The times are the median over the rounds of `cursor synth`'s
own measurement of the fallback (`--summary`), which covers all of it: building the rules, the
decomposition, the first greedy order, the search, and the levels of the order or the shrinking of
the conflicting rules. The run used an Intel Xeon at 2.30 GHz with 4 cores, at commit `6d041e2`
(`eval/results/env-fallback-compare.json`; the later commits change no result, and one of them
makes the learn search the default).
Every verdict agrees, every round gives its search's verdict, and the solver search's is the
corpus run's on every input. `eval/results/fallback-compare.csv` has one row per input, every round
included, and `eval/results/fallback-compare.md` lists its columns.

Summed over the 263 inputs that reach a search, the only ones on which the two fallbacks run
different code, the graph-based fallback takes 324 ms and the SMT fallback 667 ms, 0.49 of the time;
the figure adds the inputs up from the smallest search to the largest:

![Fallback time of the 263 inputs that reach a search, summed from the smallest search to the largest, under both fallbacks](eval/figures/f11_fallback_total.png)

Every input, one point each:

![Fallback time and synthesis time per input under both searches, 2,834 inputs](eval/figures/f9_fallback_compare.png)

| What the SMT fallback needed (corpus run) | Inputs | SMT: median | Max | Total | Graph-based: median | Max | Total | Graph-based faster | Within noise | Slower |
|---|---|---|---|---|---|---|---|---|---|---|
| Decomposition | 1,920 | 0.049 ms | 27.9 ms | 906 ms | 0.048 ms | 29.2 ms | 903 ms | 98 | 1,729 | 93 |
| First greedy order | 651 | 0.090 ms | 18.8 ms | 419 ms | 0.091 ms | 26.0 ms | 435 ms | 22 | 593 | 36 |
| Exact search (CDCL solver) | 63 | 0.506 ms | 53.2 ms | 426 ms | 0.382 ms | 21.7 ms | 194 ms | 28 | 35 | 0 |
| No safe order (proof) | 200 | 0.206 ms | 31.0 ms | 242 ms | 0.106 ms | 9.30 ms | 130 ms | 91 | 105 | 4 |
| All | 2,834 | 0.064 ms | 53.2 ms | 2.0 s | 0.062 ms | 29.2 ms | 1.7 s | 239 | 2,462 | 133 |

On the 2,571 inputs that the decomposition or the first greedy order settles, both searches run
the same code and give the same order, so the ratio of their times measures the noise: a median of
1.000, and 0.69 to 1.43 from the 5th to the 95th percentile. A search counts as faster or slower
here only outside 0.69 to 1.44 (that band, made symmetric), which is why the first two rows still
have a few percent of their inputs on either side. The inputs that reach a search, by what settled
them under the graph-based one (speedup: the SMT time over the graph-based time):

| Settled under the graph-based fallback | Inputs | Graph-based faster | Within noise | Slower | Speedup: median | Geometric mean | Min | Max | SMT total | Graph-based total |
|---|---|---|---|---|---|---|---|---|---|---|
| Learning | 63 | 28 | 35 | 0 | 1.35 | 1.44 | 0.73 | 3.62 | 426 ms | 194 ms |
| No safe order | 200 | 91 | 105 | 4 | 1.37 | 1.65 | 0.54 | 18.74 | 242 ms | 130 ms |
| All that reach a search | 263 | 119 | 140 | 4 | 1.37 | 1.60 | 0.54 | 18.74 | 667 ms | 324 ms |

The graph-based search orders all 63 inputs that have an order by learning, after at most 389
dead ends, and hands none to the solver; its order is the SMT fallback's on 9 of them, and each is
checked against every rule. On the 263 inputs together it takes 324 ms, 0.49 of the SMT
fallback's 667 ms. It is faster outside the noise band on 119 of them and slower on 4 tiny proofs
(at most 7 rules: 0.04 to 0.12 ms, against 0.03 to 0.08 ms). Its largest speedup is 18.7
(`double-igp` on WideJpn with 20 flows, seed 1: 0.076 ms against 1.42 ms), and its slowest input
takes 21.7 ms (`halve-igp` on Ntelos with 20 flows, seed 0, against 53.2 ms). By the rules left in
the cyclic components after the decomposition, that is, by the size of what is left to search:

| Rules in the cyclic components | Inputs | SMT: median | Total | Graph-based: median | Total | Graph-based / SMT, totals | Speedup: median | Graph-based faster | Within noise | Slower |
|---|---|---|---|---|---|---|---|---|---|---|
| Under 1,000 | 209 | 0.169 ms | 136 ms | 0.097 ms | 59.5 ms | 0.44 | 1.35 | 93 | 112 | 4 |
| 1,000 to 9,999 | 36 | 2.22 ms | 136 ms | 1.54 ms | 86.0 ms | 0.63 | 1.31 | 15 | 21 | 0 |
| 10,000 to 49,999 | 14 | 9.33 ms | 227 ms | 7.19 ms | 108 ms | 0.48 | 1.54 | 7 | 7 | 0 |
| 50,000 or more | 4 | 44.0 ms | 168 ms | 17.5 ms | 69.8 ms | 0.42 | 2.56 | 4 | 0 | 0 |

![Speedup of the graph-based fallback per input against the rules left to search, 263 inputs](eval/figures/f10_fallback_speedup.png)

Both fallbacks run the same steps around the search: building the rules, the decomposition, the
first greedy order and, with an order, its levels. On the 2,571 inputs that these steps settle
they take 1.33 s and 1.34 s in all. Where the search needs few dead ends, the same steps are most
of either time, and the ratio stays nearer 1: on the 178 inputs that need at most 6 dead ends the
graph-based fallback takes 0.67 of the SMT fallback's time (82 ms against 123 ms), on the 85 that
need more 0.44 (241 ms against 544 ms), and 0.41 on the 13 of these with 10,000 rules or more
(141 ms against 346 ms). In the row of 1,000 to 9,999 rules the inputs with at most 6 dead ends
carry a third of the SMT fallback's time (a tenth to a fifth in the other rows), and the
graph-based fallback takes 0.70 of the time on them, hence the 0.63 of that row.

**Earlier versions.** The first run of this comparison (commit `1139e07`) timed the first version
of the learn search, which went back to the empty state after every dead end and ran Kahn's loop
over every rule of the component each time. Over all 2,834 inputs its fallback took 78.1 s,
against 6.8 s with the SMT fallback; on the 263 inputs that reach a search 72.8 s against 1.7 s,
51.9 s of it on the two inputs that it handed to the solver after 1,000 dead ends (`double-igp` on
`ba:50:2` with 50 flows, seed 13, and `halve-igp` on Ntelos with 20 flows, seed 0) and 10.9 s on
`double-igp` on Geant2012 with 20 flows, seed 0 (97.5 ms with the SMT fallback). The current learn
search (learning at the earliest point after which a dead end was certain and jumping back there
instead of starting over, rules activated in rounds and checked through watched pairs, the
mirrored direction) took 355 ms against 702 ms on those 263 inputs in a second run (commit
`16495e5`). The shared steps have been made faster since, for both searches: on the 2,571 inputs
that they settle they took 5.0 s with the SMT fallback in the first run, 1.63 s in the second and
1.33 s now.

### A data-center change: hardware refresh of a Clos fabric (`clos-refresh`)

Not one of the paper's scenarios; added to this repository as a realistic data-center change.
`cursor gen clos-refresh --topology clos:<pods>` builds it (docs/design.md, section 11, "The Clos
refresh").

**The fabric.** A three-tier Clos with 4 spine planes of 4 spines each. Every pod has 4 ToRs and
4 fabric switches, one per plane; every ToR is linked to the 4 fabric switches of its pod, and
the fabric switch of plane `p` to the 4 spines of plane `p`. All links have the same IGP weight,
so ECMP spreads the traffic between two racks over every shortest path: 16 paths between racks in
different pods (one per spine), 4 inside a pod (one per fabric switch). The size is the number of
pods; the spines have one port per pod.

**The change.** Old switches are replaced by new ones at two tiers and at different places:

- in planes 0 and 1 the first spine is retired and replaced by a new spine;
- in every fourth pod (0, 4, 8, ...) one fabric switch is retired and replaced, in plane 2 or 3
  (alternating from pod to pod).

Every port of the switches that stay is in use, so a new switch can only be cabled by moving the
cables of the switch it replaces, one at a time. Each update moves one cable: it removes the link
to the old switch and adds the link to the new one on the same port. A spine replacement is one
`up-` move per pod (the fabric switch's uplink); a fabric switch replacement is 4 `dn-` moves (the
spines' downlinks) and 4 `tor-` moves (the racks' uplinks). New switches start without links and
old ones end without links, ready to be pulled.

**The requirement.** Every pair of racks in different pods keeps at least 14 of its 16 ECMP paths
at every step, and every pair in the same pod 3 of its 4: no more than half a plane of capacity
between any two racks may be in maintenance at once (`--min-paths` changes the 14).

**Why the order matters.** A cable move costs paths in two ways:

- After pod A has moved its uplink to a new spine, its racks share no spine at that position with
  the racks of a pod B that has not: every rack pair between A and B loses one path until B moves
  too.
- While a fabric switch is being replaced, a rack still on the old switch reaches the spines whose
  cables are still on the old switch, and a rack on the new switch those already moved. With `m`
  of the 4 spine-side cables moved, the first kind of rack keeps `4 - m` of its 4 paths in that
  plane and the second `m`. The only way through is "half and half": two spine-side cables, then
  every rack, then the other two. Each rack then loses 2 paths at most, the whole slack.

Orders an operator might write down, walked concretely on 64 pods (`walk --order`, every
configuration rebuilt and every rack pair counted):

| Order | First unsafe configuration |
|---|---|
| As the generator lists the updates: spine moves, then per fabric switch its spine-side cables before its racks | after 131 updates: the third spine-side cable of pod 0 leaves its racks on the old switch with 1 path in plane 2, 13 in total |
| Racks first ("re-home the racks, then move the spine side") | after 129 updates: the first rack on the new switch has no path through it, 12 in total |
| Pod by pod, each pod's fabric switch done half and half | after 3 updates: pod 0 is ahead of every other pod on both new spines (2 paths lost), and its first spine-side cable costs a third |
| The two tiers in parallel (two crews) | after 3 updates, 13 paths |
| Every fabric switch at the same time, each half and half (one crew per pod) | after 17 updates: racks of pods 0 and 4 lose 2 and 1 paths, 13 in total |
| Fabric switches one at a time, half and half, then the spines | safe |

Of 2,000 random orders, all 2,000 break a rule, on 16 pods and on 64 (the rules are exact, so
each of them passes through an unsafe configuration). The safe orders interleave the two tiers:
a fabric switch may only be half done while every other pod agrees with its pod on both spine
positions, so the spine moves have to happen in complete waves between fabric swaps, and fabric
swaps one at a time. The fabric tier needs its half-and-half order even alone; the spine tier
alone is safe in any order (below), but the two interfere: each fits in the slack, both together
do not.

The stringent rules of a fabric swap are cyclic: for a rack on the old switch "its move before
the last of three spine-side moves", for a rack on the new switch "one of three spine-side moves
before its move", and the stringent forms put the rack's move both before and after the same
spine-side moves. The level-based synthesis therefore finds no order for any of these instances
(`--no-fallback` stops with exit code 4, on 64 pods after 0.9 s), and every order below is found by
the exact search on the A-B rules, by its solver step. The tables were measured with the solver
search, the default then (`scripts/clos.sh` passes `--fallback-search solver`); the learn search,
the default now, is compared after them.

| Pods | Switches (of which new) | Links | Updates | Rack pairs | Rules | Engine | Whole run | Peak memory |
|---|---|---|---|---|---|---|---|---|
| 8 | 84 (4) | 256 | 32 | 496 | 952 | 13 ms | 19 ms | 48 MB |
| 16 | 150 (6) | 512 | 64 | 2,016 | 5,216 | 41 ms | 49 ms | 72 MB |
| 32 | 282 (10) | 1,024 | 128 | 8,128 | 23,680 | 200 ms | 208 ms | 142 MB |
| 48 | 414 (14) | 1,536 | 192 | 18,336 | 55,392 | 579 ms | 592 ms | 198 MB |
| 64 | 546 (18) | 2,048 | 256 | 32,640 | 100,352 | 1.08 s | 1.10 s | 260 MB |
| 96 | 810 (26) | 3,072 | 384 | 73,536 | 230,016 | 3.65 s | 3.69 s | 427 MB |
| 128 | 1,074 (34) | 4,096 | 512 | 130,816 | 412,672 | 6.62 s | 6.67 s | 685 MB |
| 192 | 1,602 (50) | 6,144 | 768 | 294,528 | 936,960 | 25.5 s | 25.6 s | 1.53 GB |
| 256 | 2,130 (66) | 8,192 | 1,024 | 523,776 | 1,673,216 | 60.0 s | 60.1 s | 2.01 GB |

Best of three runs, 4 threads. Rack pairs are the property instances, one per pair of ToRs. At 256
pods the engine spends 34.9 s on the symbolic execution and the covers (20.8 million cubes before
deduplication: the rack pairs of two pods without a fabric swap give the same rules), 4.4 s
normalizing and 20.1 s in the exact search. The returned orders were walked concretely on 64, 128
and 256 pods without a violation (Tests).

With two spines replaced in each of planes 0 and 1 (`--spine-swaps 2`), the spine tier alone is no
longer safe in any order (a pod may be at most two spine positions ahead of another), and the
rules grow by about a factor of three:

| Pods | Updates | Rules | Engine | Whole run | Peak memory |
|---|---|---|---|---|---|
| 8 | 48 | 4,008 | 26 ms | 31 ms | 50 MB |
| 16 | 96 | 18,464 | 99 ms | 106 ms | 110 MB |
| 32 | 192 | 78,720 | 487 ms | 497 ms | 260 MB |
| 48 | 288 | 180,768 | 1.31 s | 1.32 s | 422 MB |
| 64 | 384 | 324,608 | 2.51 s | 2.53 s | 628 MB |
| 96 | 576 | 737,664 | 7.44 s | 7.47 s | 1.24 GB |
| 128 | 768 | 1,317,888 | 17.2 s | 17.3 s | 2.11 GB |
| 192 | 1,152 | 2,979,840 | 63.3 s | 63.4 s | 4.49 GB |

The row of 192 pods is a single run. Each tier alone, on 64 pods: the default spine replacements
give no rule at all (two pods differ in at most two spine positions, which the slack absorbs); two
spines per plane give 64,512 rules, which the greedy step of the exact search settles (engine
0.75 s); the fabric swaps alone give 37,376 rules and need its solver (engine 0.60 s).

**Under the learn search, the default now.** The learn search gives the same verdicts here, but
a fabric swap needs more dead ends than its budget: from 32 pods on it reaches 1,000 dead ends in
every cell and hands the component to the solver, which then finds the order. The fallback's time
under both searches (`--summary`, single runs, 4 threads), with the dead ends of the learn search;
`SEARCH=learn scripts/clos.sh` prints the tables above under the learn search:

| Pods | Solver search | Learn search | Dead ends | `--spine-swaps 2`: solver search | Learn search | Dead ends |
|---|---|---|---|---|---|---|
| 8 | 0.59 ms | 0.32 ms | 4 | 3.1 ms | 4.5 ms | 80 |
| 16 | 5.1 ms | 7.0 ms | 112 | 8.4 ms | 20.8 ms | 210 |
| 32 | 15 ms | 105 ms | 1,000, then the solver | 58 ms | 166 ms | 1,000, then the solver |
| 48 | 61 ms | 142 ms | 1,000, then the solver | 177 ms | 399 ms | 1,000, then the solver |
| 64 | 130 ms | 302 ms | 1,000, then the solver | 513 ms | 972 ms | 1,000, then the solver |
| 96 | 620 ms | 738 ms | 1,000, then the solver | 1.59 s | 2.45 s | 1,000, then the solver |
| 128 | 0.88 s | 1.39 s | 1,000, then the solver | 8.93 s | 9.44 s | 1,000, then the solver |
| 192 | 9.33 s | 8.24 s | 1,000, then the solver | 29.1 s | 41.9 s | 1,000, then the solver |
| 256 | 20.4 s | 17.5 s | 1,000, then the solver | | | |

The learn search is slower on 14 of the 17 cells, and the engine time changes by about as much as
the fallback's: on 64 pods 1.22 s against 1.03 s, on 192 pods with two spines per plane 70.5 s
against 57.2 s. On 192 and 256 pods with one spine per plane its fallback is the shorter one, in
these single runs. The solver search needs 133 rounds and 23 conflicts on 64 pods. The fabric
swaps alone hand over as well (64 pods, `--spine-swaps 0`: 0.22 s against 0.06 s), and two spines
per plane alone are settled by the first greedy order under either search. The orders of the two
searches differ (113 and 121 levels on 64 pods), and each is checked against every rule; the
learn search's order on 64 pods was also walked concretely (`walk`, 257 configurations, 8.4
million property checks) without a violation.

What the scenario leaves out, by choice: fabric swaps only in planes without spine replacements.
In a plane with both, the cable between an old fabric switch and the retired spine becomes one
between two new switches, and a pod in the middle of its fabric swap must agree with every other
pod on which of the two spines it uses. With the default requirement a hand-built instance of that
layout on 16 pods had a safe order with two swapped pods in the plane, and none with three: the
exact search proved it in 0.8 s. With spare ports (`--free-ports`, every move split into adding the
new link and removing the old one) the stringent rules are acyclic and the level-based synthesis
gives two levels (every addition, then every removal), but a rack pair with both cables of a move
counts extra paths, and the covers grow too fast: 1.58 million rules and 13 s at 8 pods with
`--max-cubes` raised; at 16 pods a violation exceeds the default limit of 100,000 cubes.

### What the main techniques bought

Each row compares the tool with one technique missing: switched off where there is a switch,
otherwise the code before the change.

| Technique | Measured on | Without | With |
|---|---|---|---|
| New BDD variables go on top of the variable order | weight-sum guards (the second workload of the BDD comparison) | 477 ns per operation; peak 209,000 nodes | 22 ns; 55,000 nodes |
| Fan-in-first visiting order of the route multiplexing graph | `fm2msrr --shared-prefix`, 250 routers: one "has a route" guard | 30,000 nodes | 162 nodes |
| IGP runs restricted by the block-cut tree | `igp_stress`, sparse, 200 routers, 20 chords | 8.3 s; 54,423 labels | 0.22 s; 2,156 labels |
| | sparse, 1,000 routers, 100 chords | over the node budget after 85 s | 1.8 s; 15,925 labels |
| | sparse, 5,000 routers, 50 chords | 25.8 s; 1,154,129 labels | 9.5 ms; 5,863 labels |
| Skipping covered waypoint instances (`--no-skip-covered` switches it off) | `fm2msrr --primary-prefix`, 200 routers | 62 ms; 2,831 labels; peak 173,957 nodes | 9.2 ms; no labels; peak 1,894 nodes |
| | 300 routers | 16.8 s; 5,856 labels; peak 16.5 million nodes | 21 ms; no labels; peak 4,937 nodes |
| | 450 routers | 3.82 s; 6,483 labels; peak 5.6 million nodes | 30 ms; no labels; peak 5,043 nodes |
| Variables of an IGP run allocated before it starts (`--igp-order first-use`) | `double-igp`, `ba:100:3`, 5 flows, seed 0 | 12.8 s; peak 13.8 million nodes | 0.31 s; peak 0.34 million nodes |
| Update set of an IGP run refined round by round (`--no-igp-refine`) | the same input | 2.73 s; peak 5.0 million nodes | 0.31 s; peak 0.34 million nodes |
| Cover extraction in the weight order (`--cover-order same`) | `double-igp`, `ba:100:3`, 20 flows, seed 0 | 5.89 s | 2.91 s |
| Covers of small violations on truth tables (`--no-small-covers`): symbolic phase; engine | `fm2msrr`, 1,000 routers, one thread | 137 ms; 240 ms | 70 ms; 178 ms |
| | the same, 4 threads | 38 ms; 142 ms | 22 ms; 119 ms |
| | `fm2msrr --egresses 1000`, 4 threads | 360 ms; 1.03 s | 190 ms; 833 ms |
| mimalloc as the allocator of the `cursor` binary (whole run; peak memory) | `fm2msrr`, 450 routers, 101,653 updates | 181 ms; 70 MB | 101 ms; 94 MB |
|  | `fm2msrr`, 1,000 routers, 500,234 updates | 843 ms; 349 MB | 588 ms; 376 MB |
|  | `acquisition`, 450 routers | 169 ms; 54 MB | 116 ms; 98 MB |
|  | `double-igp`, `ba:100:3`, seed 1 | 459 ms; 31 MB | 344 ms; 78 MB |
|  | `fm2msrr --primary-prefix`, 450 routers, `--no-skip-covered` | 3.61 s; 211 MB | 3.17 s; 280 MB |
| Lookup tables with a fast hash, sized once, when the model is built | `fm2msrr`, 1,000 routers: building the model (mimalloc on both sides) | 323 ms | 160 ms |

The rows on the variable order, the visiting order, the block-cut tree and the lookup tables were
measured when each change was made (the lookup-table row is the best of five runs, against a build
with the standard library's tables). The block-cut rows therefore show the tool of that time on
both sides; the stress table of "IGP scenarios" has today's numbers for the same inputs. Everything
else is the final code, both sides of a row in the same pass: the truth-table rows and the
allocator rows are the best of seven runs taken in turns, every other row is a single run. The
table of "IGP scenarios" has four more inputs for the three IGP switches. The orders with and
without skipping are both safe; the rule sets can differ, because a skipped instance contributes
no rules of its own.

## Limits

- **Cyclic stringent rules.** The level-based synthesis of the paper orders the updates by the
  stringent form of the rules (every update of N before every update of P). That form can be
  contradictory although a safe order exists. The fallback then decides exactly (Results, "The
  fallback on the A-B rules"). Deciding the A-B rules is NP-complete in general ("b between a and c"
  is two such rules), so the search has budgets: the learn search hands a component to the solver
  after 1,000 dead ends (`--max-dead-ends`), and the solver has a conflict budget
  (`--max-conflicts`; exit code 1 when it is spent). Where the stringent rules are cyclic:
  - IGP scenarios with several waypoint flows, and sometimes with one. Seeds out of 20 whose
    stringent rules are acyclic, by number of flows (`double-igp`; `halve-igp` gives the same
    counts):

    | Topology | 1 flow | 2 flows | 3 flows | 5 flows |
    |---|---|---|---|---|
    | `abilene` | 20 | 16 | 15 | 6 |
    | `ring:12` | 20 | 17 | 10 | 5 |
    | `grid:4x4` | 19 | 10 | 5 | 1 |
    | `grid:5x5` | 17 | 12 | 8 | 2 |
    | `ba:30:2` | 18 | 13 | 10 | 5 |
    | `ba:50:2` | 14 | 13 | 11 | 9 |

    This is why the generator draws one flow by default. On every one of the other inputs, 408 of
    the 960 of the two scenarios, the fallback finds an order.
  - Waypoints towards a prefix under the default reading, when link weights change and no other
    property covers them (section "The waypoint property, in two readings").
- **Symbolic weights on grids and dense graphs.** A distance label exists for every distinct path
  cost, and its guard is a function of every weight on the paths. On sparse and hierarchical
  topologies the block-cut tree and the corridor keep this small. Inside one large biconnected
  component they do not help: with five flows a 6 by 6 grid takes 31 ms, but the 8 by 8 and the 16
  by 16 grid exceed the default budget of 33.5 million BDD nodes after 60 s and 156 s, a sparse
  network of 5,000 routers with 500 chords does after 35 s, and on the 10 by 10 grid one violation
  has more than 100,000 cubes (table "IGP scenarios"). Such a run ends with an error that names the
  budget (`--max-nodes`, `--max-cubes`), not with the machine out of memory.
- **Waypoint flows whose rules are too many to list.** On a 100-router power-law topology 24 of 50
  generated inputs with 1 to 20 flows are undecided with the default budgets, and each stops at a
  single flow. For 12 the violation of that flow has more than 100,000 prime cubes, for 12 the
  analysis exceeds the node budget (Results, "IGP scenarios"). Larger budgets settle few of them.
  With ten times the cubes, four of the first twelve complete (222,661 to 288,236 rules). One of
  the second twelve, run with three times the nodes, exceeds that budget as well, after 159 s, and
  for its destination the answer is the obstacle: with four of its 155 updates fixed to one of
  their sixteen values, the violation of that one case already has 7.19 million BDD nodes and
  273,510 cubes (`docs/design.md`, section 7). A search for a better variable order, tried there
  as well, makes three of the decided inputs two to three times faster and decides none of the 24.
  A rule is one cube, so a method that lists the rules is bound by their number.
- **A prefix announced by many routers.** The violation of "some route to the prefix" is the
  conjunction of "no route from e" over the announcing routers e, and its cover, one A-B rule per
  cube, grows quickly with their number (`fm2msrr --shared-prefix`):

  | Routers | Announcing `shared` | Updates | Cubes without the prefix | Cubes with it | Rules | Engine | Peak memory |
  |---|---|---|---|---|---|---|---|
  | 100 | 10 | 5,106 | 2,192 | 2,484 | 1,412 | 3.0 ms | 34 MB |
  | 200 | 20 | 20,226 | 9,773 | 12,349 | 5,776 | 14 ms | 64 MB |
  | 300 | 30 | 45,311 | 22,997 | 92,885 | 14,849 | 241 ms | 174 MB |
  | 450 | 45 | 101,653 | 54,565 | stops: one violation has more than 100,000 cubes | | 2.06 s | 485 MB |

  At 100, 200 and 300 routers the rules, the levels and the order are identical with and without the
  prefix: every cube of `shared` is subsumed by a rule of one egress's own prefix. The extra cubes
  are pure cost. Raising the limit does not help at 450 routers: with `--max-cubes 100000000` the
  process grew to about 13 GB and was killed by the kernel after 76 s. The default limit exists to
  stop such a run early with a message.
- **Hot potato under changing weights.** Choosing between equally preferred egress routers by IGP
  cost makes the selection a function of the weight variables on all candidate paths. The
  generator's `shared` prefix does not show it, because its reachability properties only need "has a
  route". Asking the same of it as a multi-path property with one path forces the exact selection:

  | Topology | Egress routers | Weight updates | Weights fixed (`fm2mcrr`) | Cross-cluster weights doubled (`fm2msrr`) |
  |---|---|---|---|---|
  | `ba:30:2` | 3 | 19 | 2.1 ms; 90 labels; peak 1,140 nodes | 2.6 ms; 241 labels; peak 5,457 nodes |
  | `ba:50:2` | 5 | 30 | 3.9 ms; 250 labels; peak 4,489 nodes | 5.2 ms; 619 labels; peak 16,337 nodes |
  | `ba:70:2` | 7 | 55 | 6.1 ms; 490 labels; peak 14,744 nodes | 50 ms; 2,995 labels; peak 351,410 nodes |
  | `ba:100:3` | 10 | 166 | 6.9 ms; 1,000 labels; peak 28,078 nodes | over the default budget of 33.5 million nodes after 10.0 s; with `--max-nodes 134217728`: 28.4 s, 14,093 labels, peak 83.0 million nodes |

  The rules are those of the plain reachability property in every row; only the cost differs.

- **The BGP model is BiNode.** A router always prefers its own eBGP-learned route, and a reflector a
  client-learned one, whatever the local preference of a route learned from elsewhere. MED is
  compared across all neighbours. A session exists whenever it is configured. The customer, peer and
  provider split of the paper's multi-AS case is not built.
- **Forwarding** follows Eq. 9 (the egress the source selects, then the IGP path to it). There is no
  hop-by-hop model, so no forwarding loops or deflections between routers that select different
  egresses.
- **Converged states only.** Updates are atomic and the network converges between two updates. Every
  configuration element may be touched by at most one update.
- **Input** is this repository's JSON model. There is no parser for vendor configurations, and
  Topology Zoo files have to be supplied (`gml:<path>`). On large instances reading the input is
  most of the run (see the phase table above).
- **A failed run reports few counters.** `--stats` adds them to the output, and a run that fails
  writes none. `--summary` still prints its line, with the number of rules once they were derived
  and, when the fallback ran, what it did.
- **Not built**, by the agreed scope: the Snowcap baseline, and the paper's comparison of the
  sequence spaces of A-B and stringent rules (Fig. 10).

## What makes it fast

| Technique | Replaces | Effect |
|---|---|---|
| Guarded values in canonical form, merged at every join (`Sym`, `sweep`) | one execution per configuration; pairwise MergeRoute | cost follows the number of distinct outcomes, not 2^n; one linear pass per merge |
| Label-setting symbolic Dijkstra | the Bellman-Ford fixpoint of Alg. 3 | every (router, cost) pair is handled once and is final; the run stops when the routers asked about are settled |
| Bounds from concrete shortest paths (all-smallest and all-largest weights) | relaxing every link in every state | pushes that cannot be a shortest path in any state are skipped; a run is confined to the corridor between its sources and the destination |
| Block-cut tree of the topology | running on the whole graph | an IGP run only sees the biconnected components between source and destination; many waypoint instances are decided without any run |
| Variables of an IGP run towards given sources allocated before it starts, in the order of a sweep across its corridor from the destination | variables in the order the run first meets them | the updates of links that are close in the graph are close in the BDD order, so the guards of the distance labels stay smaller (Results, "IGP scenarios"); runs without sources, where several destinations share one manager, keep the first-use order |
| Update set of an IGP run refined round by round | a variable for every update in the corridor | a run only has variables for the updates on shortest paths from its sources in some state; the others are fixed at their smallest weight, and a final round that needs no further update proves the result exact |
| Cover extraction in a manager of its own, in the order of decreasing variable weight when that keeps the violation small | extraction in the run's manager and order | the node budget holds during the extraction, and the cover of a large violation takes seconds where the run's order can take minutes |
| Covers of violations over at most six updates computed on 64-bit truth tables | the recursion over BDD nodes with its tables | no node is made and no table is touched; in the BGP scenarios the violations are this small (all 99,397 of them at 500,234 updates) |
| Contracted connectivity graph | weighted runs for reachability | reachability costs as much as the links that are added or removed, not the size of the network; nothing at all when no link changes |
| Push-based evaluation of the route multiplexing graph | the pull form of Eq. 6 over all in-edges | only routers that have a route to announce are visited: O(n) instead of O(n^2) edge visits per prefix in a full mesh |
| Prefix classes and collapsed mode | one propagation per prefix, full selection everywhere | prefixes with identical announcements are computed once; when only "has a route" matters, one guard per router |
| Tiered BGP selection | IGP cost for every comparison | steps 1 to 6 of the ranking are plain numbers; the symbolic IGP is consulted only between equally ranked routes with different egress routers |
| Visiting order that keeps related variables adjacent | breadth-first topological order | smaller BDDs for the route guards (Results, "What the main techniques bought") |
| One arena per task, reset between tasks; variables numbered on first use, newest on top | a global manager with reference counts and garbage collection | no bookkeeping per operation; a task that touches 40 of 100,000 updates works in a 40-variable space; tasks run in parallel without sharing |
| Prime irredundant covers, deduplication, subsumption | raw DNF | fewer and shorter clauses, so weaker stringent rules and fewer avoidable cycles |
| Skipping instances that are already covered | computing every violation | a waypoint instance whose relaxed violation is implied by the rules of other instances needs no IGP analysis |
| One hub node per rule, Kahn's algorithm with longest-path layering | iterative align-and-push | levels in linear time |
| Fallback: settle rules by the stringent order of the components, a checked greedy order, and only then a search that takes in the rules its candidate order violates, by default the learn search, which learns A-B rules at its dead ends | one SMT problem over every A-B rule | the search sees a few rules of a few components, or nothing; on the corpus inputs that need a search the learn search takes half the solver's time (Results, "The fallback on the A-B rules") |
| Flat layouts (CSR graphs, clause arena, inline small vectors), fat LTO | pointer-heavy structures | constant factors |
| mimalloc as the allocator of the binary; the model's lookup tables with a fast hash, sized once | the system allocator; SipHash tables that grow | reading an instance is millions of small allocations and lookups, and on large instances it is most of the run (Results, "What the main techniques bought") |

`docs/design.md` describes each of them, with the argument for why each pruning rule is exact.

## Input

An instance is one JSON object. Routers and links form the IGP; `ibgp` sessions and `external`
routes form BGP; an update is a named bundle of deltas; properties name what must hold in every
intermediate configuration.

```json
{
  "routers": ["R1", "R2", "R3"],
  "links": [{"a": "R1", "b": "R2", "weight": 5}, {"a": "R2", "b": "R3", "weight": 7}],
  "ibgp": [{"a": "R1", "b": "R2", "kind": "peer"}, {"a": "R1", "b": "R3", "kind": "client"}],
  "external": [{"router": "R3", "prefix": "d", "local_pref": 100, "as_path_len": 1, "origin": 0, "med": 0}],
  "updates": [{"id": "u1", "deltas": [{"set_weight": {"a": "R1", "b": "R2", "weight": 10}}]}],
  "properties": [{"reachability": {"src": "*", "prefix": "*"}}]
}
```

- `"kind": "client"` means `b` is a route-reflector client of `a`.
- Deltas: `set_weight`, `add_link`, `remove_link`, `add_session`, `remove_session`, `set_session`,
  `add_external`, `remove_external`, `set_external`.
- Properties: `reachability {src, dst | prefix}`, `waypoint {src, dst | prefix, via}`, `multipath
  {src, dst | prefix, min_paths}`; `"*"` stands for every router or every prefix.
- Every configuration element may be touched by at most one update, updates are atomic, and the
  network is assumed to converge between two updates.

`docs/design.md`, section 4, has the full format and the validation rules.

## Scenarios and topologies

`cursor gen` builds the nine scenarios of the paper's evaluation, one that adds eBGP changes, and
one data-center change of this repository (`clos-refresh`, Results):

| Name | From | To |
|---|---|---|
| `fm2scrr` / `scrr2fm` | full iBGP mesh | one route-reflector cluster (and back) |
| `fm2mcrr` / `mcrr2fm` | full iBGP mesh | several clusters (and back) |
| `fm2msrr` | full iBGP mesh | several clusters, with the weight of every cross-cluster link doubled |
| `double-igp` / `halve-igp` | IGP weights | all doubled / all halved; waypoint properties |
| `acquisition` / `split` | two networks | merged into one cluster (and back) |
| `fm2mcrr-rehome` | full iBGP mesh; eBGP sessions at the egress routers | several clusters, and every egress router's eBGP session moved to a router of its cluster (Results, "iBGP and eBGP changes together") |
| `clos-refresh` | a three-tier Clos fabric (`--topology clos:<pods>`) | new spines and fabric switches in place of old ones, one cable move per update; ECMP path counts between racks |

Topologies: `abilene` (built in), `ring:<n>`, `grid:<w>x<h>`, `ba:<n>:<m>` (Barabasi-Albert, a
power-law degree distribution as in the paper's synthesized networks) and `gml:<path>` for a
Topology Zoo file. Topology Zoo files are not bundled. `clos-refresh` takes
`clos:<pods>[:<planes>:<spines>:<tors>]` (defaults 4, 4, 4) and the flags `--spine-planes`,
`--spine-swaps`, `--fabric-every`, `--min-paths` and `--free-ports`.

The route reflectors are the routers of highest degree, as in the paper. Everything the paper leaves
open is a flag with a default: the weight range, the number of egress routers, the number of
clusters, the number of waypoint flows, and two optional prefixes. `--shared-prefix` adds one prefix
announced by every egress. `--primary-prefix` adds one prefix with a preferred and a backup egress,
and waypoint properties that the preferred one stays selected, for the paper's "require the egress
point to always be chosen"; `--waypoints-only` then drops the reachability properties.
`docs/design.md`, section 11, defines every scenario exactly.

## Model

- **IGP.** Positive integer link weights; shortest paths with equal-cost multi-path forwarding
  (`--no-ecmp` for one next hop per router). A waypoint is violated if any shortest path misses it;
  a multi-path property counts distinct shortest paths.
- **BGP.** The BiNode abstraction of the paper: per router a best route and a best route among those
  learned over eBGP or from clients; route reflection; the ranking is client- or eBGP-learned first,
  then local preference, AS-path length, origin, MED, eBGP over iBGP, IGP cost to the egress, egress
  id. A route is usable only where its egress is reachable in the IGP.
- **External destinations** follow Eq. 9: the egress the source selects, then the IGP path to it. A
  waypoint towards a prefix is violated where some shortest path to the selected egress misses the
  waypoint. With `--egress-waypoints`, a waypoint at a router that announces the prefix means "the
  source selects that router as egress" instead. That is the stronger property, and the path to the
  egress is then not examined.
- **Rules.** A violation cube with positive literals P and negative literals N gives the A-B rule
  "one update of N before the last update of P" (Eq. 11) and the stringent rule "every update of N
  before every update of P". Levels come from the stringent rules.

## Where the implementation differs from the paper

| Paper | Here | Why |
|---|---|---|
| Eq. 12 prints the positive-literal updates as the pre-group | negative-literal updates first | Eq. 11 requires it; applying the positive-literal updates first is exactly the unsafe state |
| Alg. 3: Bellman-Ford fixpoint over entry lists | label-setting symbolic Dijkstra | same distances, nothing is revised; checked against a literal transcription of Alg. 1 to 3 |
| Eq. 6 evaluated per node over all in-edges | pushed along out-edges of routers that have a route | same routes; checked against a pull-form transcription |
| Raw DNF of the violation | prime irredundant cover, then deduplication and subsumption | same violation set, fewer and shorter clauses |
| Levels by repeated align-and-push | Kahn's algorithm with longest-path layering | the fixpoint that process converges to, in one pass |
| Fallback: the A-B rules of all clauses as one SMT problem | the same problem behind three exact steps (settle by the stringent rules, greedy order, rules added only when violated), decided by default by a search that learns A-B rules at its dead ends, or by a built-in solver (`--fallback-search solver`) | same verdicts, checked against Z3 on the paper's formula; far fewer constraints reach the search |
| The fallback returns positions `x_u` | levels derived from the found order | the output keeps one format: level 0 first, any order inside a level |
| A client- or eBGP-learned route is "always preferred" (BiNode) | implemented as the first step of the ranking | makes the BiNode announcement rule exact; it is also where the model differs from a network whose policies break that assumption |

## Where the implementation differs from the plan

`docs/plan.md` is the plan as approved. What changed while building:

- Seven crates instead of five: the model and the rules became crates of their own so that they
  build and test without the engine.
- No export or import of BDDs between tasks. Tasks that need IGP results towards the same egress
  routers are grouped into one task instead, so nothing crosses managers.
- The BDD kernel puts a new variable on top of the order, not at the bottom: guards grow by
  conjunction with brand-new variables, and that is then a single new node.
- The IGP executor is restricted by the block-cut tree, and can collect garbage when a run of its
  own exceeds the node budget. Neither was in the plan; both came from measurements.
- An IGP run towards given sources allocates its variables before it starts (the boundary order),
  and it is repeated with a growing set of updates until a round needs no further one. The cover
  of a violation is extracted in a second BDD manager of the same task: for large violations in
  another variable order, and for violations over at most six updates on a truth table, without
  any BDD operation. All four came from measurements on generated inputs (Results, "IGP
  scenarios" and "What the main techniques bought"); each has a switch (`--igp-order`,
  `--no-igp-refine`, `--cover-order`, `--no-small-covers`).
- The BGP ranking puts the BiNode class first, visits the route multiplexing graph fan-in first, and
  selects tier by tier.
- A waypoint instance towards a prefix is skipped when the rules of other instances already cover
  it, and the node budget is checked after every property instance, not only inside the IGP runs.
  Both came from one measurement (Results, "What the main techniques bought").
- `--egress-waypoints` and `cursor gen --waypoints-only` were added for the paper's waypoint
  experiment. They are opt-in; the default reading of a waypoint is Eq. 9.
- The `cursor` binary uses mimalloc. The plan listed it among the things to build "only if a profile
  asks for them"; the phase times of large runs did.
- The test kit also checks returned orders by walking them concretely (layer 6 of the tests and the
  `walk` example). The plan had concrete configurations only in the brute-force layer. Like that
  layer, the walks are test code that the tool does not link.
- Levels are numbered in the order of application, level 0 first.
- The randomized tests use a seeded generator in the repository (SplitMix64) instead of `proptest`,
  so a failure is reproduced by its seed and the tests add no dependency.
- `synth` has exit codes of its own for an unsafe end configuration (3), for "no safe order exists"
  (5) and, with `--no-fallback`, for cyclic stringent rules (4); the plan only had the error
  messages.
- `clos-refresh`, a data-center change (Results), is not in the plan or the paper. It builds its
  own Clos fabric and lives next to the nine scenarios, outside `Scenario::ALL`; the `walk`
  example takes it and can walk an order from a file (`--order`).
- The plan's scope left out an exact search for cyclic stringent rules. It was added afterwards as
  the paper's fallback on the A-B rules, with a built-in solver in place of an SMT solver (Results,
  "The fallback on the A-B rules"). The learn search, which needs no solver, came later and is now
  the fallback's default.

## Tests

```bash
./ci.sh
```

runs formatting, lints and `cargo test --workspace --release` (222 tests). GitHub Actions runs the
same script on every push to `main` and on every pull request (`.github/workflows/ci.yml`, Rust
1.97.0). The layers:

1. **BDD kernel against truth tables**: every operation, exhaustively for small functions and on
   random expressions; covers are checked to equal the function, with every cube prime and none
   redundant. The covers computed on truth tables are compared cube by cube with the recursion
   over BDD nodes: every function of up to four variables, and 20,000 random functions each of
   five and of six variables with their complements. In the engine the clauses of 400 violations
   over 1 to 9 updates are the same with and without them.
2. **Symbolic against symbolic**: the IGP executor against a literal transcription of Alg. 1 to 3,
   the BGP executor against a pull-form evaluation of Eq. 6, in one BDD manager so that equal
   functions are equal handles.
3. **Golden cases from the paper**: Fig. 3 (distances per state) and Fig. 1 with Table I (violation
   sets, the three rules, the two levels).
4. **Brute force on tiny instances** (at most 10 updates): all 2^n configurations are built
   concretely and compared with the symbolic result, on several thousand random networks per test.
   This is the only place where all configuration states are enumerated. Every concrete evaluation
   (this layer, the walks of layer 6 and the example below) lives in `cursor-testkit`, which the
   tool does not link.
5. **Rules**: for up to 7 updates every permutation is checked against the definition of the A-B
   rules, of normalization and of the stringent levels.
6. **Scenario instances**: every scenario on small topologies; each returned order is walked and
   every prefix of it checked concretely.
7. **Determinism**: identical output for 1 and 4 threads.
8. **The fallback, on generated scenarios only**: 24 inputs from the generators (`double-igp` and
   `halve-igp` on `abilene` and `ba:50:2` with 20 and 50 flows, `fm2msrr` waypoints on `ba:100:3`),
   all with cyclic stringent rules. Every step of the fallback is reached on a named input. Orders
   are checked against every rule and walked concretely at every prefix; on Abilene the verdict,
   order or no order, is compared with the exhaustive search over all 2^14 configurations; a
   reported set of conflicting rules is confirmed by a search over all orders of the updates it
   involves; each step switched off in turn gives the same verdicts. With `CURSOR_Z3` set to an SMT
   solver binary, its verdict on the exported formula is compared on every input. The learn search
   passes the same checks with the same verdicts, with its counters asserted (dead ends where the
   solver would run, proofs from a knot that waits for nothing, no hand-over, the count of graphs),
   and so do its settings (decomposition off, one dead end allowed, learnt rules ranked like any
   other); on one more corpus input the learnt-first ranking needs fewer dead ends. The learn
   search is also checked on hand-traced rule sets with their exact counters. Tests on
   hand-written and random networks run with the fallback off.
9. **The IGP speed-ups, on generated scenarios**: each of them changes how a result is computed
   and must not change the result. With the update set refined, every violation is the same
   Boolean function as without (516 runs of 14 inputs, compared in one BDD manager). No manager
   grows past twice the node budget in any phase, and a run that collects garbage gives the
   label DAG of one that does not. The covers of 153 violations, 28 of them extracted in the
   weight order, equal their violations, with every cube prime and none redundant. Under either
   variable order of the runs and of the extraction the synthesis ends the same way, and every
   order found is walked concretely. A run without sources allocates its variables on first use
   under either setting.
10. **The Clos refresh**: counts, names and both end fabrics of generated instances; on 25 tiny
    fabrics (at most 16 updates, requirements around the default) the verdict, order or no order,
    is compared with the exhaustive search; larger ones are walked concretely and must need the
    exact search; the order in which the generator lists the updates is unsafe. End to end, the
    binary finds an order at 8 pods, reports none with one more required path, and rejects the Clos
    flags on other scenarios.

Beyond the test suite, the test kit has an example that checks the order of a larger instance end to
end. It generates the instance, synthesizes, then builds each of the n + 1 configurations along the
returned order concretely (plain Dijkstra, plain BiNode) and checks every property in it:

```bash
cargo run -p cursor-testkit --release --example walk -- fm2msrr ba:100:3
```

| Instances walked | Configurations | Property checks | Violated |
|---|---|---|---|
| all nine scenarios on `ba:100:3` (294 to 5,106 updates) | 32,851 | 30,080,070 | 0 |
| `fm2msrr` on `ba:100:3` with `--primary-prefix`, with `--shared-prefix`, and with `--primary-prefix --waypoints-only --egress-waypoints`; `fm2mcrr` with `--primary-prefix --waypoints-only` | 20,262 | 12,372,025 | 0 |
| `double-igp` and `halve-igp` on `ba:100:3` with seed 1 (245 rules in 5 levels) | 590 | 590 | 0 |
| `fm2msrr` on `ba:200:3` with `--primary-prefix` (20,226 updates) | 20,227 | 88,654,941 | 0 |
| `fm2mcrr-rehome` on `ba:100:3` (4,960 updates) | 4,961 | 4,961,000 | 0 |
| control: `fm2msrr` on `ba:100:3` with the order walked backwards (`--reversed`) | 5,107 | 5,107,000 | 2,244,845 |
| `clos-refresh` on `clos:64`, `clos:128` and `clos:256`; with `--spine-swaps 2` on `clos:64` and `clos:128`; a hand-written safe order on `clos:64` (fabric switches one at a time, half and half, then the spines) | 3,206 | 733,919,872 | 0 |
| control: five hand-written operator orders on `clos:64` (Results, "A data-center change") | 1,285 | 41,942,400 | 357,824 |

In total 23 orders, 82,097 configurations and 869,988,498 property checks without a violation. This
is test code: it walks one order, and the tool does not link it. Every configuration is evaluated
from scratch, so it is practical up to some tens of thousands of updates.

## Reproducing the numbers

Build first (`cargo build --release`). Every instance is generated deterministically from its flags,
so the commands below reproduce the instances exactly; times will differ with the machine. The
allocator rows of "What the main techniques bought" compare this build with one made with
`--no-default-features`.

The scaling table, the best of five runs per cell (`REPS=1 scripts/scale.sh 450` runs one row once):

```bash
scripts/scale.sh
```

One row by hand, which also gives the counters and the phase times (replace 450 by the number of
routers):

```bash
./target/release/cursor gen fm2msrr --topology ba:450:3 -o reach.json
```

```bash
./target/release/cursor synth reach.json --stats --summary -o reach.out.json
```

```bash
./target/release/cursor gen fm2msrr --topology ba:450:3 --primary-prefix -o both.json
```

```bash
./target/release/cursor synth both.json --stats --summary -o both.out.json
```

```bash
./target/release/cursor gen fm2msrr --topology ba:450:3 --primary-prefix --waypoints-only -o waypoint.json
```

```bash
./target/release/cursor synth waypoint.json --egress-waypoints --stats --summary -o waypoint.out.json
```

`--summary` prints one line on standard error: routers, updates, rules, levels, exit code and the
engine time in seconds, then what the fallback did and its counters (`-` when it did not run). `--stats` adds the counters (labels, BDD nodes, cubes, deferred and covered
instances) and the time of every phase to the output file. Leave out `--egress-waypoints` for the
default reading, and add `--no-skip-covered` to compute every waypoint instance.

The exact-selection run of the hot-potato limit replaces one property of a `--shared-prefix`
instance:

```bash
./target/release/cursor gen fm2msrr --topology ba:70:2 --shared-prefix -o shared.json
```

```bash
sed 's/{"reachability":{"src":"\*","prefix":"shared"}}/{"multipath":{"src":"*","prefix":"shared","min_paths":1}}/' shared.json > exact.json
```

```bash
./target/release/cursor synth exact.json --stats --summary -o exact.out.json
```

The table of generated IGP inputs with several waypoint flows. Arguments are passed on to
`cursor synth`; `CURSOR` names another build to measure on the same inputs, `CELLS` other cells,
`LIMIT` the seconds a run may take (60 by default), and `RAW` keeps one line per input:

```bash
RAW=igp-inputs.tsv scripts/igp.sh
```

```bash
scripts/igp.sh --max-cubes 1000000
```

The fallback's tables, under the solver search with which they were measured (`Z3` names an SMT
solver binary for the reference columns and can be left out; `RAW` keeps one line per input; a run
that exceeds `LIMIT` seconds, 60 by default, is stopped and counted as such). The IGP rows of
Abilene and `ba:50:2` take about 8 minutes with Z3, the rows of `ba:100:3` with ten seeds about 50
minutes, most of it on inputs that run into the limit, and the BGP scenarios about 5 minutes:

```bash
Z3=/path/to/z3 RAW=igp.tsv TOPOLOGIES="abilene ba:50:2" scripts/fallback.sh igp
```

```bash
Z3=/path/to/z3 RAW=igp100.tsv TOPOLOGIES=ba:100:3 SEEDS=10 scripts/fallback.sh igp
```

```bash
Z3=/path/to/z3 RAW=bgp.tsv scripts/fallback.sh bgp
```

One input by hand, with the fallback's counters and the paper's formula for an external solver:

```bash
./target/release/cursor gen double-igp --topology abilene --flows 20 --seed 1 -o igp.json
```

```bash
./target/release/cursor synth igp.json --stats --summary --smt2 igp.smt2
```

The learn search's tables, from every corpus input with cyclic stringent rules. The corpus results
(`eval/results/corpus.jsonl.gz`) name the inputs, and `eval/fetch-zoo.sh` fetches the Topology Zoo
files that many of them use. The run takes about 35 minutes and writes `eval/results/learn.jsonl`;
`eval/report.py` writes the tables to `eval/tables`:

```bash
eval/fetch-zoo.sh
```

```bash
python3 eval/eval.py learn
```

```bash
python3 eval/report.py
```

The two rankings of the learn search on the 263 inputs that need a dead end (about 4 minutes):

```bash
python3 -c 'import gzip, json; [print(r["scenario"], r["topology"], r["flows"], r["seed"]) for r in map(json.loads, gzip.open("eval/results/corpus.jsonl.gz", "rt")) if r["outcome"] in ("solver", "none")]' > ranking-inputs.txt
```

```bash
cargo run -p cursor-testkit --release --example learn_ranking -- ranking-inputs.txt
```

The two searches timed side by side on the same inputs, three rounds each (about 80 minutes on
4 cores; it needs the Topology Zoo files of `eval/fetch-zoo.sh`). `run` writes
`eval/results/fallback-compare.jsonl`; `report` writes `eval/results/fallback-compare.csv` (one row
per input), `eval/results/fallback-compare.md` (the tables and the columns) and the figures
`eval/figures/f9_fallback_compare.png`, `eval/figures/f10_fallback_speedup.png` and
`eval/figures/f11_fallback_total.png` (it needs matplotlib):

```bash
python3 eval/fallback_compare.py run
```

```bash
python3 eval/fallback_compare.py report
```

One input by hand under the learn search; the `search` line of `--summary` gives the graphs
explored, the dead ends and the learnt rules:

```bash
./target/release/cursor gen double-igp --topology ba:50:2 --flows 50 --seed 12 -o learn.json
```

```bash
./target/release/cursor synth learn.json --fallback-search learn --summary --stats -o learn.out.json
```

The whole corpus again under the learn search, every input whose analysis gave rules in the corpus
run (about 50 minutes on the rerun's machine; `--undecided` adds the 480 others, 6.6 hours there,
nearly all of it spent reaching the budgets and the time limit again). It writes
`eval/results/corpus-learn.jsonl`; `eval/report.py` writes its tables to `eval/tables`,
`eval/plot.py` (which needs matplotlib) the figure to `eval/figures`, and `eval/export.py` every
record as a row of `eval/export/corpus_learn.csv`, for plotting elsewhere:

```bash
python3 eval/eval.py corpus-learn
```

```bash
python3 eval/report.py
```

```bash
python3 eval/plot.py
```

```bash
python3 eval/export.py
```

The graphs explored in every experiment of the paper, by scenario: `manifest` deals the 29,361
inputs into 20 shards, `run --shard <i>` runs one (shard 0 to 19; about 35 to 70 minutes each on
4 cores, with the Topology Zoo files of `eval/fetch-zoo.sh`; it resumes where it stopped), and
`report` writes `eval/results/graphs/report.md` from every shard there is:

```bash
python3 eval/graphs.py manifest
```

```bash
python3 eval/graphs.py run --shard 0
```

```bash
python3 eval/graphs.py report
```

The table of `fm2mcrr-rehome` (best of five runs per cell; `REPS=1 scripts/rehome.sh 450` runs one
row once), and the plans checked against its rules for one size:

```bash
scripts/rehome.sh
```

```bash
cargo run -p cursor-testkit --release --example rehome_plans -- ba:450:3
```

The tables of the Clos refresh (engine time, best of `REPS` runs, 3 by default; the whole-run
times and peak memory of the README come from the same commands run under a timer), under the
solver search with which they were measured; `SEARCH=learn` runs the learn search, the default:

```bash
scripts/clos.sh
```

One size by hand, its order walked concretely, and an operator's order checked:

```bash
./target/release/cursor gen clos-refresh --topology clos:64 -o clos.json
```

```bash
./target/release/cursor synth clos.json --stats --summary -o clos.out.json
```

```bash
cargo run -p cursor-testkit --release --example walk -- clos-refresh clos:64
```

```bash
cargo run -p cursor-testkit --release --example walk -- clos-refresh clos:64 --order my-order.txt
```

`my-order.txt` holds update names or update indices separated by white space (or a `cursor synth`
output).

The other tables:

```bash
scripts/sweep.sh
```

```bash
SEED=1 scripts/sweep.sh
```

```bash
cargo run -p cursor-testkit --release --example igp_stress -- sparse:1000:100 5 1 100 --threads 1
```

```bash
cargo run -p cursor-testkit --release --example walk -- fm2msrr ba:100:3
```

```bash
cargo run -p cursor-bdd --release --example gate
```

## Repository layout

```
crates/
  cursor-bdd/        BDD engine: complement edges, per-task arena, prime covers
  cursor-model/      JSON spec, lowered model with guarded facts, validation
  cursor-rules/      clause database, normalization, stringent levels, sequence check; the fallback:
                     exact search on the A-B rules (SAT core, acyclicity theory), SMT-LIB export
  cursor-core/       symbolic execution: sym, igp, blocks, fwd, bgp, pipeline
  cursor-scenarios/  topologies, the nine scenario generators, fm2mcrr-rehome and the Clos refresh
                     (clos.rs)
  cursor-cli/        the `cursor` binary: gen, synth
  cursor-testkit/    test-only: paper-literal references, brute force, stress, walk,
                     rehome_plans and learn_ranking examples
.github/workflows/   CI: runs ci.sh
ci.sh                formatting, lints and the test suite
docs/plan.md         the plan
docs/design.md       implementation notes: interfaces, algorithms, why each pruning rule is exact
eval/                the evaluation harness (eval.py: corpus, the corpus under the learn search,
                     fallback, learn search, scaling, SMT; report.py and plot.py: tables and
                     figures; export.py: CSV files; fallback_compare.py: the two searches of the
                     fallback timed side by side; graphs.py: the graphs explored in every
                     experiment, in shards; fetch-zoo.sh: the Topology Zoo)
eval/figures/        the figures shown above (plot.py, fallback_compare.py)
examples/            small instances
scripts/scale.sh     the scaling table
scripts/sweep.sh     every scenario on a list of topologies, one table
scripts/fallback.sh  the fallback's tables: what settles each input, what reaches the solver
scripts/igp.sh       generated IGP inputs with several waypoint flows: how many are decided, how fast
scripts/rehome.sh    the table of fm2mcrr-rehome
scripts/clos.sh      the tables of the Clos refresh
```
