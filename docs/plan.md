# CURSOR in Rust: update-order synthesis as one symbolic execution

This is the plan as it stood before the first line of code. The implementation followed it with
a few changes, listed in the README under "Where the implementation differs from the plan";
`docs/design.md` describes what was actually built.

## Context

The repository is empty. This plan builds CURSOR (Chen and Gao, "Configuration Update Synthesis Through Order Rules") from scratch. Input: an initial network configuration, a set of n updates leading to the target configuration, and safety properties. Output: an order of the updates in which every intermediate configuration is safe.

The whole computation is one symbolic execution. Each update gets a Boolean variable (applied or not), routing is computed once with those variables left symbolic, and every intermediate result carries a BDD saying in which configuration states it holds. **The tool never instantiates or simulates a configuration state**: not the 2^n possible ones, and not the n+1 along the output sequence.

Scope: the paper's pipeline only (forwarding-path derivation for IGP and BGP, order rules, stringent rules, level-based synthesis); input is a vendor-neutral model plus generators for the paper's scenarios. Efficiency is a primary requirement, with 10^5 or more updates as the target scale.

## The three picks

| | Pick | Reason |
|---|---|---|
| Language | Rust, stable (rustc 1.97 is installed) | No GC, explicit memory layout and monomorphized generics, as in C++. rayon gives the per-destination parallelism; proptest and criterion carry the test and benchmark strategy. Neither engine below depends on the Rust ecosystem being mature. |
| BDD engine | `cursor-bdd`, written in this repo | The workload is millions of BDDs over a handful of variables each, drawn from up to 10^5 variables, each living only for one destination's computation. A kernel built for exactly that (section 1) avoids the per-operation bookkeeping of general libraries. |
| Symbolic execution engine | `cursor-core`, written in this repo: guarded value summaries (`sym`) plus an IGP executor and a BGP executor | No existing engine fits (below). Roughly 1,500 lines, specialized to routing. |

Why not an existing engine:

- **Symbolic execution.** haybale (Rust), KLEE and angr execute programs (LLVM IR, binaries) one path at a time and ask an SMT solver at each branch. Here the program is fixed routing semantics and every branch condition is a Boolean function of the n update variables, so a BDD decides it exactly and no solver is needed. What fits is the value-summary style of symbolic execution (as in MultiSE): every value is a set of guarded alternatives, and states merge at every join. That is what `sym` implements.
- **BDD.** Rust has real options: OxiDD (complement edges, MTBDDs, parallel apply; its README claims parity with CUDD and Sylvan), biodivine-lib-bdd, rsdd. OxiDD is the serious one. Its manager is created with a fixed node capacity and a thread pool, with levels declared up front: a design aimed at a few very large diagrams. Its API documentation could not be consulted while planning, so rather than argue from its internals, milestone M1 measures.
- **Gate at M1.** Benchmark `cursor-bdd` against OxiDD on a workload shaped like ours (tiny guards over a 10^5-variable universe, weight-sum guards, cover extraction). If OxiDD is within 1.5x, switch to OxiDD behind the same `cursor-bdd` API and delete the custom kernel. Nothing else changes either way.

## How the paper reads as symbolic execution

| Symbolic execution | Paper | Code |
|---|---|---|
| Symbolic input | `v_i`, one per update | BDD variable, allocated on first use |
| Path condition | configuration state `s` | `Bdd` guard |
| Symbolic value | route with entries `(c : s)` | `Sym<V>`: distinct values with disjoint guards |
| Branch on a symbolic input | PropagateRoute case 3 | split the guard on that variable |
| Infeasible branch | PropagateRoute cases 1 and 2 | the AND with the literal is empty; dropped |
| State merge | MergeRoute | `sweep`: the first candidate in rank order wins each state |
| Failed assertion | property violated | violation guard, one BDD per property instance |
| Counterexamples | DNF clauses | prime cover of the violation guard; one A-B rule per cube |

## Architecture

```
model: initial config + updates + properties
  slicer: which destinations, which parts are symbolic at all
    IGP tasks, one per destination    -> label DAG  -> property DPs -> violation BDDs
    BGP tasks, one per prefix class   -> Sym<route> -> properties   -> violation BDDs
                                                          prime cover -> clauses
  clause database (dedup, subsumption) -> stringent graph -> levels -> sequence -> replay check
```

```
Cargo.toml                 workspace; release profile: fat LTO, codegen-units = 1, panic = abort
crates/
  cursor-bdd/              BDD engine: src/{lib,manager,ops,isop,portable}.rs
  cursor-core/             symbolic execution engine and pipeline
    src/model/             network IR, updates as guarded facts, properties, validation, JSON
    src/sym/               Sym<V>, candidates, sweep, VarMap (update id <-> local variable)
    src/igp/               symbolic Dijkstra, label DAG, bound pruning
    src/bgp/               BiNode and RMG construction, topological order, push propagation, ranking
    src/fwd/               property DPs: reachability, waypoint, multi-path
    src/rules/             clause database, dedup, subsumption
    src/synth/             stringent graph, levels, sequence, replay check
    src/pipeline.rs        slicer, task scheduling, deterministic merge, stats
  cursor-scenarios/        Topology Zoo GML loader, power-law generator, the nine scenarios
  cursor-cli/              `cursor gen` and `cursor synth`
  cursor-testkit/          dev-dependency only: paper-literal references, tiny brute-force check
```

Input model (this is the paper's Fig. 3). An update is a named bundle of deltas, so per-session and per-router granularity are both expressible:

```json
{ "routers": ["R1","R2","R3"],
  "links":   [{"a":"R1","b":"R2","weight":5}, {"a":"R1","b":"R3","weight":20}, {"a":"R2","b":"R3","weight":17}],
  "updates": [{"id":"u1","deltas":[{"set_weight":{"a":"R1","b":"R3","weight":10}}]},
              {"id":"u2","deltas":[{"set_weight":{"a":"R1","b":"R2","weight":1}}]}],
  "properties": [{"waypoint":{"src":"R3","dst":"R1","via":"R2"}}] }
```

## Design, stage by stage

### 1. BDD engine (`cursor-bdd`)

- `Bdd` is a `u32`: node index plus a complement bit. Negation is free; equality and the tests "is false" / "is true" are integer comparisons.
- One `Manager` per task (one IGP destination or one BGP prefix class), kept in a thread-local and `reset()` between tasks. No reference counts and no garbage collector on the normal path. A mark-and-compact pass, with roots read from the task's own tables, exists only as a safety valve for unusually large tasks.
- Variables are numbered locally, in order of first use inside the task. A task that touches 40 of 100,000 updates works in a 40-variable space, related variables end up adjacent in the order, and nothing is sized by the global update count.
- Storage: 12-byte nodes in one `Vec`, an open-addressing unique table over a flat `Vec<u32>`, a direct-mapped lossy operation cache.
- Operations: `and`, `or`, `and_not`, `ite`, `restrict`, `eval` at a point, `isop` (Minato-Morreale prime irredundant cover, returned as cubes), and `export` / `import` of a frozen, manager-independent form keyed by global update ids for the rare hand-off between tasks.

### 2. Symbolic values (`sym`)

- `Sym<V>` is a small inline vector of `(value, guard)` pairs with distinct values and pairwise-disjoint guards. This is the paper's `(c : s)` entry list in canonical form. States covered by no entry mean "no route".
- One primitive does all selection. `sweep` takes candidates `(key, value, guard)` sorted best-first by a concrete key and walks them once: each candidate gets the states not yet taken (`guard AND NOT taken`), and the walk stops as soon as every state is covered. It replaces the pairwise entry-by-entry loop of MergeRoute (Alg. 2) with a linear pass, and the same routine implements BGP's `f_sel` (Eq. 6) and hot-potato tie-breaking.
- A value whose guard is TRUE takes a concrete fast path with no BDD calls.

### 3. IGP: symbolic Dijkstra (`igp`)

Alg. 3 is a Bellman-Ford fixpoint: routes are improved and re-merged until nothing changes. Link weights are positive, so the same result can be computed label-setting style, where nothing is ever revised.

- A priority queue ordered by cost holds `(cost, router, guard, via)`. Pop every item for the smallest `(cost, router)`, remove the states in which that router is already settled, and what remains is a final label: "in states G this router's distance is exactly `cost`". Projected onto any single state the run is exactly Dijkstra's algorithm, which is why labels are final. It is `sweep` with the candidates generated lazily.
- Relaxing an edge splits a guard only when the edge's weight or existence depends on an update that the guard does not already decide (the three cases of PropagateRoute, Alg. 1).
- Result per destination: a **label DAG**. Nodes are labels `(router, cost, guard)`; edges are next hops, each with its own guard (several per label under ECMP). Cost strictly decreases along edges, so it is acyclic even though next hops differ between states.
- Pruning: no pushes into states where the neighbour is already settled; two concrete Dijkstra runs (all-minimum and all-maximum weights) bound every router's distance and discard edges that cannot lie on a shortest path in any state (the Fig. 3 observation about R2, generalized); stop as soon as every router that a property asks about is settled in all states.
- If no update touches a link or a weight, IGP is not symbolic at all: one concrete all-pairs table.

### 4. BGP: push propagation over the RMG (`bgp`)

- Build the Route Multiplexing Graph once: `best` and `dbest` nodes per router, edges from the BiNode rules for the peer and client sessions of both configurations, each edge carrying its presence condition (always, only before update u, only after update u). Sort it topologically once; it does not depend on the prefix.
- Group external prefixes into classes with identical announcements; one task per class.
- Evaluate push-based in topological order. Seed `dbest` at the egress routers; only nodes that receive a non-null route are visited, and only their out-edges are followed. In a full mesh the pull form of Eq. 6 inspects on the order of n^2 edges per prefix class; pushing inspects only edges that leave routers with something to announce, which is O(n) for a single-egress prefix.
- Selection at a node is `sweep` over the received candidates, sorted by that router's ranking: client- or eBGP-learned first (BiNode), then local preference, AS-path length, origin, MED, eBGP over iBGP, IGP cost to the egress, egress id. When IGP distances are themselves symbolic, each candidate is expanded by its egress's distance labels so the sort key stays concrete; states in which the egress is unreachable drop out by themselves.
- Two algebras run on the same propagation code. "Presence" keeps one BDD per node (does this router have any route) and suffices when the properties only ask for reachability and no update adds or removes links. Full selection is used otherwise.

### 5. Forwarding paths and properties (`fwd`)

Paths are never enumerated. The path guards of Eq. 7 to 9 (conjunctions along hops) are computed as dynamic programs over the label DAG, in label-creation order, which is already topological.

- Reachability: the states in which the source has no label (IGP) or no selected route (BGP).
- Waypoint: `avoid[label]` is the set of states in which some forwarding path from that label to the destination misses the waypoint; the violation is `avoid` at the source.
- Multi-path: `count[label]` as a `Sym<u8>` that saturates at the required number of paths.
- External destinations (Eq. 9): for each egress e, "the source selects e" AND "the property fails on the IGP path to e".

### 6. Order rules (`rules`)

- One violation BDD per property instance. Evaluate it at the all-false and all-true points first: if either is violated, the initial or the target configuration is itself unsafe and no order exists. Report that and stop.
- Extract a prime irredundant cover with `isop`. A cube with positive literals P and negative literals N is one A-B rule: some update in N must be applied before the last update in P. Primes are the shortest clauses, which keeps the stringent rules as weak as they can be.
- Clause database in SAT-solver layout (one flat literal array plus offsets): global deduplication by hash, then subsumption removal (a clause that contains another is redundant) using occurrence lists and 64-bit signatures. Every clause keeps a provenance id (property, source, destination) for diagnostics.
- Violation BDDs are not OR-ed across source-destination pairs. Under an unlucky variable order that union is exponentially large even when every piece has three variables.

### 7. Synthesis (`synth`)

- Stringent rule per clause: every update in N before every update in P. (See the note on Eq. 12 under assumptions.)
- One hub node per rule (N to hub, hub to P), so a rule costs |N| + |P| edges, not |N| x |P|.
- Levels by Kahn's algorithm with longest-path layering. This is the fixpoint that the paper's repeated "align and push" converges to, computed in one linear pass. Higher levels are applied first; order inside a level is free and is emitted by update id so output is deterministic.
- A cycle means the stringent rules cannot all hold. The tool reports the cycle and the provenance of the rules on it. The paper's heuristic has no answer in that case, and exact search is out of scope.
- Last step: replay the sequence against the clause database with one counter per clause (linear time) and assert that no clause ever becomes true. This evaluates the rules along the sequence; it does not recompute routing.

### 8. Pipeline and parallelism (`pipeline.rs`)

- A slicer decides, from the model alone, which destinations are needed, whether IGP and BGP are symbolic at all, and which BGP algebra each prefix class needs. Example: updates that only change weights cannot change IGP reachability, so that property costs nothing.
- Tasks: one per needed IGP destination, then one per prefix class. They are independent, so they run under rayon, each on its thread's `Manager`. Results cross tasks only when updates affect both IGP and BGP (frozen distance labels for the egress routers).
- Results are merged in task order and rules are sorted canonically, so output is identical for any thread count.
- `--stats` prints counters (nodes created, cache hit rate, labels, queue pushes, clauses before and after dedup), so efficiency can be tracked independently of the machine.

## Where the speed comes from

| # | Technique | Replaces | Effect |
|---|---|---|---|
| 1 | Canonical guarded values, merged at every join | one execution per configuration | cost follows the number of distinct outcomes, not 2^n |
| 2 | Symbolic Dijkstra with final labels | Alg. 3 fixpoint with repeated re-merging | each (router, cost) is handled once; early exit |
| 3 | Push-based sparse RMG evaluation | Eq. 6 pull over all in-edges | O(n) instead of O(n^2) edge visits per prefix class in a full mesh |
| 4 | Per-task arena BDDs with local variable numbering | global manager with reference counts and GC | no bookkeeping per operation; tasks parallelize trivially |
| 5 | Slicing: concrete IGP when untouched, presence-only BGP, bound pruning, only the requested destinations | uniform full symbolic evaluation | most scenarios skip most of the symbolic machinery |
| 6 | One linear `sweep` | pairwise MergeRoute | O(k) instead of O(k^2) guard operations per merge |
| 7 | Prime covers, dedup, subsumption | raw DNF | fewer and weaker rules, so fewer avoidable cycles |
| 8 | Hub-node graph and Kahn layering | iterative align-and-push | linear time |
| 9 | Flat layouts (CSR graphs, clause arena, inline small vectors), fat LTO | pointer-heavy structures | constant factors |

Built only if a profile asks for them: radix heap, per-node support masks, a 64-bit truth-table fast path for guards over at most six variables, PGO, mimalloc.

Expectation to confirm or refute at M5: a full-mesh to route-reflector migration with 10^5 updates (about 450 routers) needs on the order of n^2 guarded operations on three-variable BDDs. The paper reports about three hours at that size; the target here is seconds to tens of seconds on this 4-core machine.

## Milestones

About 8,000 lines including tests. Each milestone lands as its own commit.

| | Deliverable | Done when |
|---|---|---|
| M0 | Workspace, release profile, `ci.sh` (fmt, clippy, test) | skeleton builds and tests run |
| M1 | `cursor-bdd` with tests and micro-benchmarks; OxiDD comparison | truth-table tests pass; gate decided and written into the README |
| M2 | Model, JSON, validation; `Sym` and `sweep`; symbolic Dijkstra and label DAG | Fig. 3 golden passes; equal to the paper-literal Alg. 1-3 reference on random networks |
| M3 | Property DPs; clause database; stringent graph, levels, replay check; `cursor synth`; generators for DoubleIGPWeight and HalveIGPWeight | end-to-end sequences for both scenarios; permutation-exhaustive rule test passes |
| M4 | BiNode and RMG; push propagation with both algebras; hot potato; external-destination properties; generators for the seven BGP scenarios | Fig. 1 / Table I golden passes; equal to the pull-based reference; all nine scenarios produce a sequence that passes the replay check |
| M5 | rayon pipeline, slicer, pruning; power-law generator; scaling benchmark; profile-driven fixes | same output on 1 and 4 threads; scaling run to at least 10^5 updates with `--stats` recorded |
| M6 | Topology Zoo loader; sweep over the nine scenarios; README with usage and measured results | one script regenerates the result tables |

## Verification

All layers run under `cargo test --workspace --release`.

1. **BDD kernel against truth tables**: exhaustive for up to 4 variables, randomized up to 16. For `isop`: the cover equals the function and every cube is prime.
2. **Symbolic against symbolic**: the Dijkstra executor against a literal transcription of Alg. 1 to 3, and push-based BGP against a pull-based evaluation of Eq. 6, on random networks. Both references live in `cursor-testkit` and are themselves symbolic. They double as the baseline for measuring what each technique buys.
3. **Golden cases from the paper.** Fig. 3: R2 to R1 costs 1 if u2 is applied and 5 otherwise; R3 to R1 costs 10 if u1 is applied, else 18 if u2 is applied, else 20. Fig. 1 / Table I: R2 loses its route exactly when "remove R2-R3" is applied and "R3 becomes client of R1" is not; expected levels are the two client sessions first, then the three removals.
4. **Tiny brute force, test-only.** The one place concrete states are enumerated: instances with at most 10 updates, all 2^n states, each compared with the symbolic result restricted to that state. It is in `cursor-testkit`, never linked into the tool.
5. **Rules are exact**: for n up to 7, every permutation is checked: it avoids all violation guards exactly when it satisfies all A-B rules, and every topological order of the stringent graph satisfies them.
6. **Determinism**: byte-identical output for `--threads 1` and `--threads 4`.

End to end:

```bash
cargo run --release -p cursor-cli -- gen fm2scrr --topology ba:450:3 --seed 1 --out fm.json
cargo run --release -p cursor-cli -- synth fm.json --stats --threads 4
cargo bench -p cursor-bdd
```

## Assumptions to confirm, and known limits

1. **Eq. 12 looks swapped.** Eq. 11 says an update from the negative literals must come before the positive ones, but Eq. 12 prints the positive-literal updates as the pre-group. Applying those first is exactly the unsafe state. The implementation applies negative-literal updates first.
2. Updates are atomic and the network converges between them; only converged intermediate states are checked. Every mutable configuration element belongs to exactly one update.
3. IGP weights are positive integers and ECMP is on. Waypoint is violated if any equal-cost path misses the waypoint; reachability is violated when no path exists.
4. BGP follows BiNode: client- and eBGP-learned routes outrank routes from non-client peers, and MED is compared across all neighbours. External routes are guarded inputs at egress routers; the multi-AS customer/peer split of reference [31] is not built.
5. The RMG must be acyclic, as the paper assumes. A cyclic route-reflector dependency between the two configurations is rejected with a diagnostic.
6. External destinations follow Eq. 9: the egress that the source selects, then the IGP path to it.
7. Generator parameters that the paper does not pin down (number of egress routers, weight range, cluster assignment) are flags with defaults. The paper's values, where known, can be passed as flags.
8. Topology Zoo files have to be supplied; they are not bundled. Without them, benchmarks use the power-law generator and hand-written topologies.
9. The Fig. 10 comparison (sequence space under A-B and stringent rules) is left out: the paper does not say how sequences were counted.

Known limits:

- **Weight-scaling scenarios.** The number of labels per router is bounded by the spread between its smallest and largest possible distance. That is fine for typical integer weights and large for very wide weight ranges; bound pruning and computing only requested destinations keep it down.
- **Rule count.** A violation set with very many prime cubes produces many rules. The tool reports the count per property and stops with a clear error above a cap.
- **Stringent cycles.** The stringent rules can be contradictory even when a safe order exists. Out of scope; reported with the offending cycle.

## References

- OxiDD: https://github.com/OxiDD/oxidd and the TACAS 2024 paper, https://link.springer.com/chapter/10.1007/978-3-031-57256-2_13
- biodivine-lib-bdd: https://docs.rs/biodivine-lib-bdd ; rsdd: https://github.com/neuppl/rsdd
- haybale: https://github.com/PLSysSec/haybale
- MultiSE (value summaries): https://cs.unibg.it/esecfse_proceedings/fse15/p842-sen.pdf
