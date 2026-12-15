# Implementation notes

`docs/plan.md` says what is being built and why. This file says how: the crate boundaries, the
interfaces between them, the algorithms, and what "done" means for each part. Paper references
(Alg. 1, Eq. 6, Fig. 3, ...) are to Chen and Gao, "CURSOR: Configuration Update Synthesis Through
Order Rules".

## 0. Ground rules

1. **Purely symbolic production path.** No code in `cursor-bdd`, `cursor-model`, `cursor-rules`,
   `cursor-core`, `cursor-scenarios` or `cursor-cli` may enumerate configuration states or compute
   routing for one concrete assignment of the update variables. Two point evaluations are allowed:
   evaluating a finished violation BDD at the all-false and all-true points (section 8), and
   checking the final sequence against the derived clauses (section 5). Concrete enumeration lives
   only in `cursor-testkit`, which is a dev-dependency and never linked into the tool.
   The generators in `cursor-scenarios` build instances, they do not synthesize: they may run
   plain graph algorithms (BFS, Dijkstra, dominators) on the topology and its initial weights to
   pick reflectors, clusters and waypoints. They never look at an intermediate configuration.
2. **Determinism.** Output must not depend on hash-map iteration order, thread count, time or
   randomness. Generators use the in-repo PRNG with an explicit seed.
3. **Safe Rust.** Every crate has `#![forbid(unsafe_code)]`. If a measured hot spot seems to need
   `unsafe`, report it instead of adding it.
4. **Dependencies.** Only those listed in `[workspace.dependencies]` in the root `Cargo.toml`.
   Report before adding another.
5. **Quality bar.** `cargo fmt`, and `cargo clippy -p <crate> --all-targets -- -D warnings` clean.
   Public items documented. Comments explain why and cite the paper where code implements it
   (for example "Alg. 1, case 3").
6. **Numeric conventions.** Router, update, prefix and link ids are dense `u32` indices. Link
   weights are `u32` in `1..=16_777_215`. Path costs are `u64`.

## 1. Crates

| Crate | Contents | Depends on |
|---|---|---|
| `cursor-bdd` | BDD engine (section 3) | nothing |
| `cursor-model` | JSON spec, lowered IR with guarded facts, validation (section 4) | serde, serde_json, smallvec, rustc-hash |
| `cursor-rules` | clause database, A-B rules, stringent rules, levels, sequence check (section 5) | nothing |
| `cursor-core` | `sym`, `igp`, `fwd`, `bgp`, `pipeline` (sections 6 to 10) | bdd, model, rules, smallvec, rustc-hash, rayon, serde |
| `cursor-scenarios` | PRNG, topologies, the nine scenario generators (section 11) | model, serde_json |
| `cursor-cli` | `cursor gen`, `cursor synth` (section 12) | core, model, scenarios, clap, serde, serde_json, mimalloc (default feature) |
| `cursor-testkit` | test-only references and brute force (section 13) | bdd, model, rules, core |

`cursor-model` and `cursor-rules` are separate crates (the plan had them as modules of
`cursor-core`) so that they can be built and tested without the engine.

## 2. Vocabulary

- **Update variable** `v_u`: true when update `u` has been applied. A **configuration state** is an
  assignment of all update variables; the initial configuration is all-false, the target all-true.
- **Guard**: a BDD over update variables, the set of configuration states in which something holds.
- **Presence**: when a configuration element exists: `Always`, `Before(u)` (only while `u` is not
  applied, guard `NOT v_u`), `After(u)` (only once `u` is applied, guard `v_u`).
- **Guarded fact**: a configuration element together with its presence.
- **Task**: one independent unit of symbolic execution (one IGP destination, or one group of BGP
  prefix classes). Each task has its own BDD manager and its own local variable numbering.

## 3. `cursor-bdd`

Reduced ordered BDDs with complement edges in one arena per manager.

```rust
#[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Bdd(u32);            // bit 0: complement flag; bits 1..: node index; index 0: terminal
impl Bdd { pub const TRUE: Bdd; pub const FALSE: Bdd;
           pub fn is_true(self) -> bool; pub fn is_false(self) -> bool; pub fn is_const(self) -> bool; }
impl std::ops::Not for Bdd      // flips bit 0, no node access

pub type Var = u32;             // manager-local, numbered in allocation order
#[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Lit { pub var: Var, pub positive: bool }

impl Manager {
    pub fn new() -> Self;
    pub fn reset(&mut self);                      // forget all nodes and variables, keep (bounded) allocations
    pub fn new_var(&mut self) -> Var;             // placed at the top of the order
    pub fn num_vars(&self) -> u32;
    pub fn num_nodes(&self) -> usize;
    pub fn lit(&mut self, var: Var, positive: bool) -> Bdd;
    pub fn and(&mut self, f: Bdd, g: Bdd) -> Bdd;
    pub fn or(&mut self, f: Bdd, g: Bdd) -> Bdd;
    pub fn and_not(&mut self, f: Bdd, g: Bdd) -> Bdd;      // f AND NOT g
    pub fn xor(&mut self, f: Bdd, g: Bdd) -> Bdd;
    pub fn ite(&mut self, f: Bdd, g: Bdd, h: Bdd) -> Bdd;
    pub fn restrict(&mut self, f: Bdd, var: Var, value: bool) -> Bdd;
    pub fn eval(&self, f: Bdd, assignment: impl Fn(Var) -> bool) -> bool;
    pub fn eval_uniform(&self, f: Bdd, value: bool) -> bool;   // every variable = value
    pub fn support(&self, f: Bdd) -> Vec<Var>;                 // ascending
    pub fn node_count(&self, f: Bdd) -> usize;
    pub fn isop(&mut self, f: Bdd, emit: impl FnMut(&[Lit])) -> Bdd;
    pub fn gc(&mut self, roots: &mut dyn FnMut(&mut dyn FnMut(&mut Bdd)));
    pub fn stats(&self) -> Stats;                 // nodes created, peak nodes, cache lookups and hits
}
```

Requirements:

- **Canonical form.** Equal functions have equal handles. With complement edges this needs one
  normalization rule (for example: the then-edge is never complemented); pick one, document it, and
  test canonicity directly.
- **Variable order.** A new variable goes above all existing ones (the newest variable is the
  root-most). Guards grow by conjunction with literals of variables they do not mention yet, very
  often brand new ones; with the new variable on top that is a single node, with the new variable
  at the bottom it would copy the guard. Code outside this crate must not depend on the order.
- **Storage.** Nodes are 12 bytes (`var`, `lo`, `hi`) in a `Vec`. The unique table is open
  addressing over a flat `Vec<u32>` with a power-of-two capacity. The operation cache is
  direct-mapped and lossy. `and` is the hot path: no allocation, commutative operand normalization
  for cache hits, terminal cases before any table access.
- **`reset`.** Cost must not depend on how large the previous task grew: if the tables grew past
  a threshold, shrink them back to the default size instead of clearing the large ones.
- **`isop`.** Minato-Morreale on the interval `[f, f]`. With `L`, `U` the lower and upper bound
  and `x` the top variable: `(c0, cubes with NOT x) = isop(L0 AND NOT U1, U0)`;
  `(c1, cubes with x) = isop(L1 AND NOT U0, U1)`; `Ld = (L0 AND NOT c0) OR (L1 AND NOT c1)`;
  `(cd, cubes without x) = isop(Ld, U0 AND U1)`; cover `= ite(x, c1, c0) OR cd`. Emit each cube once
  through `emit` (literals root first; callers sort), using a literal stack rather than
  materializing intermediate cube lists. The cover must equal `f`, and every cube must be a prime
  implicant and irredundant. `f = FALSE` emits nothing; `f = TRUE` emits one empty cube.
- **`gc`.** A safety valve for unusually large tasks, never called on the normal path. The caller
  passes a function that visits every handle it holds. The manager calls it once to mark, compacts
  the arena preserving index order (children always have smaller indices than parents), rebuilds
  the unique table, clears the cache, then calls it again to rewrite each handle in place.

Tests (a truth-table reference lives in the test code, not in the library):

- canonicity and every operation against truth tables: all pairs of functions over 3 variables
  exhaustively; random expression trees over up to 16 variables;
- `isop`: cover equals `f`; each cube implies `f`; dropping any literal breaks that; dropping any
  cube breaks equality. All functions over 4 variables, random functions over up to 12;
- `gc` and `reset`: handles keep their truth tables across `gc`; a reset manager behaves like a
  new one.

Benchmarks (criterion, `benches/`), and the same workloads through OxiDD in a second bench target
so the two can be compared:

- **W1, tiny guards**: per simulated task, pick about 40 ids out of a 100,000-id universe, allocate
  local variables on first use, run about 2,000 mixed `and` / `or` / `and_not` / emptiness tests on
  functions of 2 to 6 variables, then `reset`. Report ns per operation.
- **W2, weight sums**: for `k` in 16..=24 variables with random weights in 1..=100, build the guard
  "sum of selected weights = c" for every reachable `c` by a layered DP. This mimics distance labels
  when weights change.
- **W3, cover extraction**: `isop` on W2 guards and on random 3-literal DNFs with 50 to 500 cubes.

The gate from the plan: if OxiDD is within 1.5x of this kernel on W1 and W2, report that clearly;
the decision to switch is taken outside this crate.

## 4. `cursor-model`

### JSON spec

```json
{
  "routers": ["R1", "R2", "R3"],
  "links": [{"a": "R1", "b": "R2", "weight": 5}],
  "ibgp": [{"a": "R1", "b": "R2", "kind": "peer"}, {"a": "R1", "b": "R3", "kind": "client"}],
  "external": [{"router": "R3", "prefix": "d", "local_pref": 100, "as_path_len": 1, "origin": 0, "med": 0}],
  "updates": [{"id": "u1", "deltas": [{"set_weight": {"a": "R1", "b": "R3", "weight": 10}}]}],
  "properties": [{"reachability": {"src": "*", "prefix": "*"}}]
}
```

- Links are bidirectional. `weight` sets both directions; `weight_ab` / `weight_ba` set them
  separately. Internally every link is two directed links.
- iBGP `kind` is `"peer"` or `"client"`. `"client"` means **`b` is a route-reflector client of `a`**.
- External route attributes default to `local_pref` 100, `as_path_len` 0, `origin` 0, `med` 0.
- `ibgp`, `external`, `updates` and `properties` may be omitted (empty); `routers` and `links` are
  required (`"links": []` for a network without links). Unknown fields are rejected.
- Deltas, one object with one key each:
  `set_weight {a, b, weight}` (both directions; add `"directed": true` for `a -> b` only),
  `add_link {a, b, weight}`, `remove_link {a, b}`,
  `add_session {a, b, kind}`, `remove_session {a, b}`, `set_session {a, b, kind}` (replace the
  existing session between `a` and `b` by this one),
  `add_external {router, prefix, ...attrs}`, `remove_external {router, prefix}`,
  `set_external {router, prefix, ...attrs}`.
- Properties: `reachability {src, dst}` or `{src, prefix}`; `waypoint {src, dst | prefix, via}`;
  `multipath {src, dst | prefix, min_paths}`. `src`, `dst` and `prefix` accept `"*"` for all
  routers or all prefixes (pairs with `src == dst` are skipped).

The spec types derive `Serialize` and `Deserialize`; the generators build them and write JSON.

### Lowered IR

```rust
pub type RouterId = u32; pub type UpdateId = u32; pub type PrefixId = u32; pub type LinkId = u32;

pub enum Presence { Always, Before(UpdateId), After(UpdateId) }

pub struct Link {                       // directed
    pub from: RouterId, pub to: RouterId,
    pub weights: SmallVec<[(u32, Presence); 2]>,   // presences pairwise exclusive; uncovered states: link absent
}
pub enum SessionKind { Peer, Client }   // Client: `b` is a client of `a`
pub struct SessionFact { pub a: RouterId, pub b: RouterId, pub kind: SessionKind, pub presence: Presence }
pub struct RouteAttrs { pub local_pref: u32, pub as_path_len: u32, pub origin: u8, pub med: u32 }
pub struct ExternalFact { pub router: RouterId, pub prefix: PrefixId, pub attrs: RouteAttrs, pub presence: Presence }

pub struct Network {
    pub routers: Vec<String>, pub updates: Vec<String>, pub prefixes: Vec<String>,
    pub links: Vec<Link>, pub sessions: Vec<SessionFact>, pub externals: Vec<ExternalFact>,
    pub properties: Vec<Property>,      // wildcards already expanded into instances, in a deterministic order
}
```

Lowering: an unchanged element gets `Always`. An element changed by update `u` becomes two facts,
the old one with `Before(u)` and the new one with `After(u)` (for a link: two weight entries). An
element added by `u` gets `After(u)`; removed by `u`, `Before(u)`.

Validation (errors name the offending items): unknown router, prefix or update names; duplicate
names; duplicate links or sessions; self-loops; weights outside the allowed range; removing or
modifying something that does not exist; adding something that exists; **any element touched by
more than one update**; properties with unknown names.

Helpers the engine needs: number of routers / updates / prefixes; a CSR of incoming directed links
per router; `igp_is_dynamic()` (some link fact is not `Always`); `links_change_existence()` (some
link is added or removed); `bgp_is_dynamic()`.

Orders the rest of the code may rely on:

- spec link `i` becomes the directed links `2i` (`a -> b`) and `2i + 1` (`b -> a`); links added by
  updates follow in update order, so the reverse of directed link `l` is always `l ^ 1`;
- sessions and external routes: initial facts in spec order, then facts created by updates in
  update order; a changed fact keeps its slot with `Before(u)` and its replacement is appended with
  `After(u)`;
- prefixes: order of first appearance (initial external routes, then deltas). A prefix exists only
  if some external route, initial or added, names it;
- property instances: spec order; a wildcard source is the outer loop and a wildcard destination
  the inner loop, both ascending; wildcard pairs with `src == dst` are skipped and exact duplicates
  dropped, so an instance's index in `Network::properties` is a unique provenance id.

A directed link counts as one element for the "touched by at most one update" rule; `add_link`,
`remove_link` and an undirected `set_weight` touch both directions.

Lowering a large instance is several million lookups (two router names per session and per
update, one session pair per update). Its tables use the Fx hash and the session table is sized
once. They are only looked up and never iterated, so the choice of hash cannot change a result.

No function in this crate evaluates a configuration at a concrete assignment.

## 5. `cursor-rules`

A violation cube with positive literals `P` and negative literals `N` is one **clause**. It is true
in exactly the states where all of `P` are applied and none of `N` is. Its **A-B rule** (Eq. 11):
some update in `N` is applied before the last update in `P`, that is
`min pos(N) < max pos(P)`. Its **stringent rule**: every update in `N` before every update in `P`.

Note on the paper: Eq. 12 prints the positive-literal updates as the pre-group. That contradicts
Eq. 11 and would drive the network straight into the unsafe state. This crate implements `N` first.

```rust
pub type UpdateId = u32;
pub struct Lit(u32);                    // update << 1 | negative
pub struct ClauseDb { /* flat literal array + offsets + provenance id per clause */ }
impl ClauseDb {
    pub fn push(&mut self, lits: &[Lit], provenance: u32);
    pub fn append(&mut self, other: &ClauseDb);
    pub fn len(&self) -> usize;
    pub fn clause(&self, i: usize) -> &[Lit];
    pub fn provenance(&self, i: usize) -> u32;
    pub fn normalize(&mut self) -> NormalizeStats;   // sort, dedup, remove subsumed
}
pub struct Levels { pub level_of: Vec<u32>, pub levels: Vec<Vec<UpdateId>> }   // levels[0] is applied first
pub fn synthesize_levels(db: &ClauseDb, num_updates: usize) -> Result<Levels, SynthError>;
pub fn sequence(levels: &Levels) -> Vec<UpdateId>;
pub fn check_sequence(db: &ClauseDb, seq: &[UpdateId], num_updates: usize) -> Result<(), CheckError>;
pub struct SubsumptionIndex { /* the clauses of one database, bucketed by a literal */ }
impl SubsumptionIndex {
    pub fn new(db: &ClauseDb) -> SubsumptionIndex;
    pub fn subsumes(&self, cube: &[Lit]) -> bool;    // some clause is a subset of the sorted cube
}
```

`check_sequence` takes the update count so that it can reject a sequence that is not a permutation
of `0..num_updates`; `CheckError::Violated { clause }` carries the clause index. A clause holding
both `v_u` and `NOT v_u` is never true: `normalize` drops it, and synthesis and the check ignore it.

- `normalize`: sort literals inside each clause; sort clauses canonically; drop duplicates (keep the
  smallest provenance id); drop every clause that is a superset of another clause (it is implied,
  and its stringent rule would only add constraints). Use occurrence lists and 64-bit literal
  signatures as SAT preprocessors do: for each clause in ascending length, scan the occurrence list
  of its rarest literal. The result must be deterministic.
- `synthesize_levels`: one hub node per clause with edges `N -> hub -> P`, so a clause costs
  `|N| + |P|` edges. Kahn's algorithm; `level_of[u]` is the length of the longest chain of updates
  that must follow `u`, plus one (sinks and updates in no clause are level 1). Higher levels are
  applied first; inside a level, ascending update id. A clause without a positive or without a
  negative literal is an error (`SynthError::Malformed`). A cycle is `SynthError::Cycle` carrying
  one concrete cycle: the updates on it and, for each step, a clause that forces it.
- `check_sequence`: positions from `seq`; every clause must satisfy `min pos(N) < max pos(P)`.
- `SubsumptionIndex` answers one question about a fixed database: is a given cube a superset of
  some clause, so that every state of the cube is a state of that clause? Each clause is stored
  once, in the bucket of its least frequent literal, with its signature. A clause can only be a
  subset of a cube that contains its bucket's literal, so a query scans the buckets of the
  cube's literals, rejects candidates by signature and confirms with a subset test. The answer
  is exact in both directions. The pipeline uses it to decide which deferred instances are
  covered (section 10); the cubes it is asked about never enter a database.

Tests: exhaustively over all permutations for random clause sets on up to 7 updates:
`check_sequence` agrees with the definition (no prefix of the sequence makes a clause true);
`normalize` does not change which permutations are accepted; when `synthesize_levels` succeeds,
every permutation that respects the stringent rules is accepted, including the produced sequence;
when it reports a cycle, no permutation respects all stringent rules. `SubsumptionIndex` is
compared with the quadratic definition on 3,000 random databases, 40 cubes each.

## 6. `cursor-core::sym`

```rust
pub struct VarMap { .. }     // update id <-> manager-local variable, allocated on first use;
                             // reset costs O(variables used), not O(number of updates)
pub struct Ctx { pub mgr: Manager, pub vars: VarMap, pub stats: TaskStats, .. }   // one per worker thread
impl Ctx {
    pub fn new(num_updates: usize) -> Ctx;
    pub fn reset(&mut self);                                 // between tasks: manager, variables, counters
    pub fn lit(&mut self, u: UpdateId, positive: bool) -> Bdd;
    pub fn presence(&mut self, p: Presence) -> Bdd;          // Always: TRUE; Before(u): NOT v_u; After(u): v_u
    pub fn cube_to_clause(&self, cube: &[bdd::Lit], out: &mut Vec<rules::Lit>);
    pub fn emit_clauses(&mut self, viol: Bdd, provenance: u32, limit: usize, db: &mut ClauseDb) -> Result<usize, TooManyCubes>;
}
pub struct Sym<V> { .. }     // SmallVec of (value, guard): values distinct, guards disjoint and never FALSE
impl<V: Copy + Eq> Sym<V> {
    pub fn new() -> Self;  pub fn clear(&mut self);  pub fn is_empty(&self) -> bool;
    pub fn entries(&self) -> &[(V, Bdd)];
    pub fn add(&mut self, mgr: &mut Manager, v: V, g: Bdd);   // OR `g` into the entry of `v`; the caller keeps guards disjoint
    pub fn guard_of(&self, v: V) -> Bdd;                      // FALSE if absent
    pub fn domain(&self, mgr: &mut Manager) -> Bdd;           // OR of all guards
}
pub struct Cand<K, V> { pub key: K, pub val: V, pub guard: Bdd }
pub fn sweep<K: Ord, V: Copy + Eq>(mgr: &mut Manager, cands: &mut [Cand<K, V>], out: &mut Sym<V>) -> Bdd;
```

`sweep` sorts the candidates by key (the key must be a total order, including the tie-break) and
walks them once: `g = cand.guard AND NOT taken`; skip if empty; add `g` to the entry for `cand.val`;
`taken = taken OR g`; stop when `taken` is TRUE. It returns `taken`. This is MergeRoute (Alg. 2) and
`f_sel` (Eq. 6). A single candidate, or a best candidate whose guard is TRUE, needs no BDD
operation.

## 7. `cursor-core::igp`: symbolic Dijkstra

Computes, for one destination `d` and all configuration states at once, every router's distance to
`d` and its shortest-path next hops. It replaces the Bellman-Ford fixpoint of Alg. 3 and produces
the same distances.

### The graph it runs on

```rust
pub struct GLink { pub from: u32, pub to: u32, pub weights: SmallVec<[(u32, Presence); 2]> }
pub struct Graph { .. }                  // nodes 0..n, directed links, CSR of incoming links per node
impl Graph {
    pub fn from_network(net: &Network) -> Graph;       // nodes are routers, link ids are the network's
    pub fn num_nodes(&self) -> usize;  pub fn link(&self, l: u32) -> &GLink;  pub fn incoming(&self, node: u32) -> &[u32];
}
pub struct Connectivity { pub graph: Graph, pub comp_of: Vec<u32>, pub num_comps: usize }
pub fn connectivity(net: &Network) -> Connectivity;
```

The executor never looks at a `Network`, only at a `Graph`. That makes the second constructor
possible. `connectivity` is the graph for questions that only ask *whether* a router can reach
another: routers joined by links that exist in every state are contracted into one node
(union-find), and every link whose existence depends on an update becomes a link of weight 1
between the two components (dropped if both ends are in the same component). Running the executor
on it gives `settled[comp]`, the states in which that component can reach the destination's
component, at a cost that depends on the number of links that are added or removed and not on the
size of the network. Link existence is symmetric in the model (`add_link` and `remove_link` touch
both directions), which is what makes plain union-find correct.

### Output

```rust
pub struct Label { pub node: u32, pub cost: u64, pub guard: Bdd, pub edges: Range<u32> }
pub struct LEdge { pub link: u32, pub next: u32 /* label index */, pub guard: Bdd }
pub struct LabelDag {
    pub dest: u32,
    pub labels: Vec<Label>,                  // in creation order: nondecreasing cost; labels[0] is (d, 0, TRUE)
    pub edges: Vec<LEdge>,                   // next hops; `next` always refers to an earlier label
    pub by_node: Vec<SmallVec<[u32; 2]>>,    // label indices per node, ascending cost
    pub settled: Vec<Bdd>,                   // OR of a node's label guards = states in which it reaches d
}
pub struct IgpOptions { pub ecmp: bool, pub max_nodes: usize }
pub fn run(ctx: &mut Ctx, g: &Graph, dest: u32, targets: &[u32], opts: &IgpOptions,
           scratch: &mut IgpScratch, out: &mut LabelDag) -> Result<(), TaskTooLarge>;
```

A label says: in the states of `guard`, `node`'s distance to `d` is exactly `cost`. An edge says:
in the states of its guard (a subset of the label's guard), forwarding over `link` to the label
`next` is a shortest path. Under ECMP several edges of one label may overlap. `targets` empty
means every node. `scratch` and `out` are reused between tasks so that a run allocates nothing once
warm.

### Algorithm

```
hi[x] = concrete Dijkstra distance to d using only links present in every state, each at its
        largest weight (infinite if there is no such path)
push (cost 0, node d, guard TRUE, via none)
loop:
    pop every queued item with the smallest (cost, node); call them the batch
    new = FALSE
    for item in batch, in ascending (link id, source label):
        g = item.guard AND NOT settled[node]
        if ECMP is off: g = g AND NOT new          // one next hop per state: the lowest link id
        if g is FALSE: continue
        record edge (item.link, item.from_label, g)
        new = new OR g
    if new is FALSE: continue
    create label (node, cost, new) owning the recorded edges; settled[node] = settled[node] OR new
    if every requested target has settled == TRUE: stop
    for each directed link x -> node:
        if settled[x] is TRUE: continue
        for each (w, presence) in link.weights:
            if cost + w > hi[x]: continue           // can never be x's minimum (upper-bound pruning)
            g = new AND presence_guard; if g is FALSE: continue      // Alg. 1 cases 1 to 3
            (no AND NOT settled[x] here: the pop subtracts the then larger settled[x])
            push (cost + w, x, g, via (link, this label))
```

Why labels are final: weights are at least 1, so when `(cost, node)` is popped every item that
could give `node` a cost of at most `cost` has already been popped; projected onto a single state
this is Dijkstra's algorithm. `settled[node]` at the time of the pop is exactly the set of states
where `node` is strictly closer, so `guard AND NOT settled` is the set where this cost is the
minimum, and overlapping items in one batch are equal-cost next hops.

Why stopping early is sound: when the last target is settled in every state, every label that a
shortest path from a target can pass through has a smaller cost and therefore exists already.

**Corridor pruning** (only when `targets` is not empty). A label of `x` with cost `c` can lie on a
shortest path from a target `s` only if `lo_s[x] + c <= hi[s]`, where `lo_s[x]` is the distance from
`s` to `x` when every link that exists in some state has its smallest weight (one more concrete
Dijkstra per target). So a push to `x` with cost `c` is skipped when `c > T[x]`, with
`T[x] = max over targets s of (hi[s] - lo_s[x])` (no limit if some `hi[s]` is infinite). The labels
that remain are exactly the labels of the unpruned run with cost at most `T[x]`: if a label of `y`
is within its limit, so is the label it was pushed from, because `lo_s` obeys the triangle
inequality along the link. In a large network this confines the run to the routers that can lie
between a source and the destination. `settled[x]` is then only meaningful for the targets and for
labels on their shortest paths.

With no dynamic link the same code runs with every guard TRUE and, thanks to the bound, pushes
only shortest-path edges; there is no separate concrete implementation.

Heap entries are ordered by `(cost, node, insertion counter)` so runs are deterministic. When the
manager holds more than `max_nodes` nodes (checked once per label) the run fails with
`TaskTooLarge`, so a pathological task ends with an error and not with the machine out of memory.
With `IgpOptions::collect` set it first garbage-collects, with every label, edge, `settled` and
queued guard as roots, and fails only if the live nodes still take more than seven eighths of the
budget (a collection that frees less would be followed by the next one a few labels later). A
collection only knows the handles of the run itself, so the option is for callers that hold no
other handle into the manager during the run: the pipeline's own connectivity and IGP tasks set
it, BGP tasks do not. Measured, the live share at the first collection is 65 to 94 percent on the
instances that exceed the budget, so collecting buys little there.

The run is not the only place where nodes are created: the dynamic programs of section 8, the
conjunctions with route guards and the cover extraction follow it. The pipeline therefore checks
the budget again after every finished instance (section 10). `collect_keeping(ctx, dag)` is the
collection for that point: the guards of the label DAG are the only roots, and every other handle
becomes invalid.

`run_within` is the same executor on the subgraph induced by a node set. The pipeline uses it with
the block-cut tree of the graph of all links that exist in some state (`cursor-core::blocks`):
every simple `s`-`d` path, in every state, stays in the blocks on the tree path from `s` to `d`, so
a run on those blocks' nodes gives the same labels for `s` and its forwarding paths. Waypoint
instances are further decided statically (waypoint an endpoint or an articulation point on the
chain: never violated; outside the chain with no chain link changing existence: violated
everywhere) or reduced to "waypoint `a -> b`" inside the one block that holds the waypoint, when no
other chain block has a link that changes existence. The module documentation gives the proofs.

## 8. `cursor-core::fwd`: properties over a label DAG

Paths are never enumerated; Eq. 7 and Eq. 8 become dynamic programs over `labels` in creation
order (which is topological, because edges point to earlier labels). A DP only visits the labels
that the source's labels can reach through edges.

- **Reachability** of `d` from `s`: violated in `NOT settled[s]`. Internal reachability never needs
  distances: use the `connectivity` graph, and no symbolic run at all when no update adds or
  removes a link (one static connectivity check).
- **Waypoint** `via` for `s -> d`: `avoid[i]` is the set of states in which some forwarding path
  from label `i` to `d` misses `via`. `avoid[i] = FALSE` if the label's node is `via`;
  `= guard` if the node is `d`; otherwise the OR over its edges of `edge.guard AND avoid[edge.next]`.
  The violation is the OR of `avoid` over the labels of `s` (FALSE if `s == via` or `d == via`).
  States in which `s` cannot reach `d` are not waypoint violations.
- **Multi-path** with threshold `k`: per label, `count[i][j]` for `j` in `0..=k` is the set of
  states in which the number of distinct forwarding paths from the label is `j`, saturating at `k`.
  The destination label has count 1. For another label, start from "0 paths in `guard`" and fold in
  each edge by a saturating convolution with `edge.guard AND count[edge.next][..]`. The violation is
  the complement of the states in which `s` has `k` paths (unreachable states violate).

```rust
pub fn waypoint_violation(mgr: &mut Manager, dag: &LabelDag, src: u32, via: u32, scratch: &mut FwdScratch) -> Bdd;
pub fn multipath_violation(mgr: &mut Manager, dag: &LabelDag, src: u32, min_paths: u32, scratch: &mut FwdScratch) -> Bdd;
```

Every property instance yields one violation BDD `viol`. Then:

1. `eval_uniform(viol, false)` true: the initial configuration violates the property;
   `eval_uniform(viol, true)` true: the target does. Either way no order exists; the instance is
   reported as unsafe and contributes no clause.
2. `isop(viol)`; each cube becomes one clause (through `Ctx::cube_to_clause`) with the property
   instance's index as provenance. More cubes than `Options::max_cubes_per_property` is an error.

Never OR violation BDDs of different instances together.

## 9. `cursor-core::bgp`

### Model

BiNode, as in section IV-C of the paper. It rests on two observations: only the best route among
those learned from route-reflector clients and over eBGP is announced to iBGP peers; and such a
route is always preferred over one learned from a non-client peer or from a route reflector. The
second observation is implemented as the first step of the ranking (below), which makes the first
one exact: whenever a router has a client- or eBGP-learned route, that route is its best route,
so "announce `dbest`" and "announce the best route if it is client- or eBGP-learned" coincide.

### Route Multiplexing Graph (built once, independent of the prefix)

Two nodes per router: `best(i)` and `dbest(i)` (the best route among those learned from eBGP and
from clients). Edges, each carrying the presence of the session fact that creates it:

- always: `dbest(i) -> best(i)`;
- peer session between `a` and `b`: `dbest(a) -> best(b)` and `dbest(b) -> best(a)`;
- client session, `b` a client of `a`: `best(a) -> best(b)` and `dbest(b) -> dbest(a)`.

Kahn's algorithm over all edges, whatever their presence, detects a cycle, which is an error
naming the routers on it: the paper's model assumes a DAG. (It happens when the client relation of
the two configurations taken together is cyclic.) The graph is only built when some property
instance has a prefix destination.

The order in which nodes are visited is not Kahn's but a depth-first postorder over in-edges
("fan-in first"): each node comes right after the nodes it depends on. Any topological order gives
the same routes; this one gives small BDDs. Update variables are created when first used, the
kernel puts a new variable on top, and a guard is small when the variables it depends on are
neighbours in the order. Kahn's breadth-first order visits every reflector after all clients, and
a client's "has a route" guard then grows roughly as 2^(number of clusters): measured on `fm2msrr`
with a shared prefix, 30,000 nodes for one guard at 250 routers against 162 with the fan-in-first
order.

### Routes, classes, tasks

Prefixes with identical sets of external facts (router, attributes, presence) form one **class**
and are computed once. Inside a class a route is identified by the index of its external fact; its
egress is that fact's router. Classes with the same set of egress routers form one **task**, so
that IGP results towards those routers are computed once per task, in the task's own manager.
Nothing is passed between managers.

### Propagation (push-based)

Seed `dbest(e)` with each external route at `e`, guarded by its presence. Visit RMG nodes in
topological order; only nodes whose inbox is not empty are visited (keep the pending nodes in a
heap keyed by topological position). At a visited node, select (below), store the result, and for
every out-edge push each `(route, guard AND edge presence)` that is not empty into the target's
inbox. Routers with nothing to announce cost nothing: in a full mesh the pull form of Eq. 6 looks
at every in-edge of every node, pushing only follows the edges that leave a router with a route.

An inbox entry is `(route, guard, class)`: class 0 for everything in `dbest(i)`'s inbox and for
what `best(i)` receives from `dbest(i)`; class 1 for what `best(i)` receives from peers and route
reflectors. Entries with the same route and class are OR-ed together first, as a balanced tree
(one by one, every intermediate result is as large as the final one). Merging stops after the
first tier that holds an entry which is TRUE and usable everywhere: nothing ranked below it can
be selected. At `best(i)` the class-0 entries are the selection of `dbest(i)` and are copied
unchanged (their guards are disjoint and already restricted to reachable egress routers).

### Selection at a node of router `i`

The ranking key, smaller is better:

1. class;
2. `u32::MAX - local_pref`; 3. `as_path_len`; 4. `origin`; 5. `med`;
6. 0 if the egress is `i` itself (learned over eBGP here), else 1;
7. IGP cost from `i` to the egress (0 if the egress is `i`);
8. egress router id; 9. route index (the position in the class's facts sorted by egress,
   attributes and presence; it never decides, because two facts of one router for one prefix
   have disjoint presences).

A route is usable at `i` only in states where `i` can reach its egress in the IGP: every candidate
guard is conjoined with `reach(i, egress)`.

Steps 1 to 6 are plain numbers; only step 7 needs the IGP, and only between routes with different
egress routers. So the walk goes **tier by tier**, a tier being the candidates with equal steps 1
to 6, best tier first, carrying the set of states already taken:

- a tier whose candidates all have the same egress needs no cost: take them in order of route
  index, each with `guard AND reach(i, egress)`;
- a tier with several egress routers is expanded by the labels of `i` in the weighted label DAG
  towards each egress: one candidate per (entry, label) with key `(cost, egress, route)` and guard
  `guard AND label.guard` (the label guards already imply reachability);
- stop as soon as every state is taken.

A node with a single candidate needs no BDD operation beyond the reachability conjunction.

### IGP information, on demand and cached per task

- `reach(i, e)`: TRUE for every pair when no update adds or removes a link and the static graph
  is connected; a static component check when no update adds or removes a link; otherwise TRUE
  for two routers in one component of the always-present links, and else `settled` of a run on
  the `connectivity` graph towards `e`'s component (section 7).
- Weighted label DAG towards `e` for the selection: computed the first time a tier with several
  egress routers needs it. It covers all routers (no targets, no corridor): which routers'
  selections will read it is not known when it is built.
- Weighted label DAG towards `e` for a waypoint or multi-path property: the selection's DAG if
  it exists. Otherwise one run with the sources of the task's waypoint and multi-path instances
  as targets (`BgpScratch::set_property_targets`, set by the pipeline before the task's first
  class), built on first use. The early exit and the corridor of section 7 then apply, and the
  run is complete for what the dynamic programs of section 8 read from a target: the labels of
  the source and the labels reachable from them through next hops. The gain depends on how
  many routers are sources: none when nearly every router is (measured, 6,483 labels against
  6,579 with 393 of 450 routers as sources), large for a few sources in a large network.

These runs do not garbage-collect (section 7): the task holds route guards and earlier label DAGs
that a collection inside the run would not know about.

With weight changes only, reachability properties therefore never run the IGP at all.

### Collapsed mode

When every property instance of a class is reachability and `reach` is TRUE for every pair (no
update adds or removes a link and the static graph is connected), which route a router selects
cannot change whether it has one. Then every external fact of the class is seeded as the same
pseudo-route, and the propagation computes "has a route" with one guard per node.

### Properties for external destinations (Eq. 9)

For source `i` and a class, with `best(i)` as `Sym<route>`:

- reachability: violated where no route is selected;
- waypoint `via`: OR over routes `r` of `selected(r) AND avoid(i)` in the label DAG towards
  `egress(r)` (the path ends at the egress, so `via == egress(r)` is satisfied; so is `via == i`).
  Where no route is selected the waypoint is not violated, as for an unreachable internal
  destination; where `i` is itself the selected egress and `via` is another router, it is, and
  that term needs no label DAG (the path is empty, so `avoid` is TRUE);
- multi-path `k`: complement of the OR over routes of `selected(r) AND (i has k paths to egress(r))`;
  violated where no route is selected.

Then the same corner checks and cover extraction as in section 8.

**Relaxed violation of a waypoint instance** (`relaxed_waypoint`): the same OR without the
`avoid` factor, that is the states in which `i` selects a route through an egress other than
`via`. It contains the exact violation, and it is a function of the selection alone: it reads no
label DAG. Weight and link updates occur in it only where the selection itself depends on them,
that is where an egress can become unreachable or where routes through different egress routers
tie in steps 1 to 6; elsewhere it mentions session and route updates only. The pipeline uses it
to skip instances that other instances already cover (section 10). There is none when nothing
would be gained: `i` is `via`, or every term is exact as it stands because its egress is `via`
(the term is FALSE) or `i` (no `avoid` factor).

**Egress reading** (`Options::egress_waypoints`, off by default). The paper words the waypoint
property of its scalability experiment as "require the egress point to always be chosen"
(section VII-C). Read literally that is a statement about the selection, not about the path. With
the option on, a waypoint instance whose waypoint announces a route of the class
(`waypoint_announces`: a static fact about the class, whatever the presence of that route) is
violated exactly where the source selects a route through another egress: `egress_waypoint`,
which is the OR above without `avoid`, and FALSE when `i` is `via`. It is the same function as
the relaxed violation, here taken as the violation itself. Consequences:

- it reads no label DAG. The IGP enters only through the selection, as described for the
  relaxed violation. In the `primary_prefix` instances of section 11 the two routes of `primary`
  differ in local preference and no link is added or removed, so these instances cause no IGP
  run and their clauses contain session updates only;
- it contains the default violation (every term `selected(r) AND avoid` lies inside
  `selected(r)`), so an order that is safe under this reading is safe under the default one;
- an instance can be violated at a corner under this reading only, namely where the source
  selects another egress and every shortest path to it passes the waypoint. It is then reported
  as unsafe like any other instance; there is no fallback to the default reading, because the
  option says what the property means.

Waypoint instances whose waypoint announces no route of the class, waypoint instances towards
routers, and reachability and multi-path instances are not affected.

### Limits of the model (documented, not fixed)

Two costs are inherent in representing the result exactly and were measured (README, "Limits"):
a prefix announced by k routers can have a violation with on the order of 2^k cubes, and choosing
between equally preferred egress routers by IGP cost while link weights change makes the
selection a function of all weight variables on the candidate paths.

MED is compared across all neighbours. An iBGP session exists whenever it is configured, without
requiring IGP reachability between its endpoints. External routes are guarded inputs at egress
routers; the customer / peer / provider split of the paper's Case 3 is not built. A router always
prefers its own eBGP-learned route, and a reflector a client-learned one, whatever the local
preference of a route learned from elsewhere: that is the BiNode assumption above, not BGP's
decision process, and it is where this model differs from a network whose policies break it.

## 10. `cursor-core::pipeline`

```rust
pub struct Options { pub threads: usize /* 0 = all cores */, pub ecmp: bool,
                     pub max_cubes_per_property: usize, pub max_bdd_nodes: usize,
                     pub skip_covered: bool /* default true; only synthesize reads it */,
                     pub egress_waypoints: bool /* default false; section 9, "Egress reading" */ }
pub enum Corner { Initial, Target }
pub struct UnsafeInstance { pub instance: usize, pub corner: Corner }
pub struct Analysis { pub clauses: ClauseDb,                 // raw: instance order, provenance = index into net.properties
                      pub unsafe_instances: Vec<UnsafeInstance>, pub stats: Stats }
pub struct Output { pub levels: Vec<Vec<UpdateId>>, pub sequence: Vec<UpdateId>,
                    pub clauses: ClauseDb /* normalized */, pub stats: Stats }
pub enum Error {
    Unsafe { instances: Vec<UnsafeInstance> },               // the initial or target configuration is unsafe
    TooManyCubes { instance: usize, limit: usize },
    TaskTooLarge { what: String, limit: usize },
    NoStringentOrder { updates: Vec<UpdateId>, clauses: Vec<Vec<Lit>>, instances: Vec<u32> },   // one cycle
    RmgCycle { routers: Vec<RouterId> },
    Unsupported { what: String },                            // kept for callers; no longer produced
    ThreadPool { message: String },
}
pub fn analyze(net: &Network, opts: &Options) -> Result<Analysis, Error>;                // every instance exactly
pub fn analyze_for_synthesis(net: &Network, opts: &Options) -> Result<Analysis, Error>;  // covered instances skipped
pub fn synthesize(net: &Network, opts: &Options) -> Result<Output, Error>;
```

1. **Slice** from the model alone. Group property instances into tasks:
   - internal destination `d`, reachability: no task when no update adds or removes a link (one
     static connectivity check, shared by all such instances); otherwise one connectivity task per
     destination component;
   - internal destination `d`, waypoint or multi-path: one weighted IGP task per `d`, planned
     with the block-cut tree (section 7) into static verdicts and restricted runs, each run in a
     freshly reset context with the instance sources as early-exit targets;
   - prefix destinations: BGP tasks as in section 9.
2. **Run tasks** on a rayon pool of `threads` workers created for the call, each worker with its
   own `Ctx` that is `reset` at the start of every task, and with a large stack (BDD recursion
   depth is the number of variables on a path). Collect per-task results in task order. The
   first failing task in task order is the one reported, whatever the thread count.
3. **Merge** into one `ClauseDb` in instance order; `synthesize` then runs `normalize`,
   `synthesize_levels`, `sequence` and `check_sequence` (a failing check is a bug and panics).

`analyze` reports unsafe instances instead of failing, so that callers can show all of them;
`synthesize` turns a non-empty list into `Error::Unsafe`. `Error` implements `Display` given a
`Network` for names (`error.describe(&net)`). `Stats` has counters only (tasks, labels, heap
pushes, pruned pushes, BDD nodes created, peak nodes, cache lookups and hits, cubes, clauses before
and after normalization, levels, and for BGP: classes, collapsed classes, RMG nodes and edges,
nodes visited, pushes, candidates, sweeps, cost tiers, IGP runs and how many of them were run
towards property sources; for the lazy pipeline below: deferred and covered instances, relaxed
cubes, second-round tasks; instances read by egress; collections made to stay within the budget)
plus wall time per phase;
nothing in `Output` or `Analysis` other than `stats` may depend on timing or on the number of
threads.

### The node budget

`max_bdd_nodes` bounds what one task may hold. `igp::run` checks it once per label (section 7).
The pipeline checks it again after every finished instance, in every task kind, because the
dynamic programs, the conjunctions with route guards and the cover extraction that follow a run
create nodes as well (before this check a task was measured at 57 million nodes against a budget
of 33.5 million). A BGP task over the budget fails with `TaskTooLarge`: it holds route guards and
label DAGs that are still needed, so nothing can be collected. A connectivity or IGP task holds
only the label DAG of its current run at that point: it first collects garbage with that DAG as
the roots and fails only if the live nodes still take more than seven eighths of the budget.

### Skipping covered waypoint instances

A waypoint instance towards a prefix has the violation `OR over r of selected(r) AND avoid_r`
(section 9). `selected(r)` depends on session and route updates and is cheap. `avoid_r` depends on
the link weights and, when weights change, needs a label DAG under symbolic weights. In the
scenario that showed the problem (`fm2msrr` with `primary_prefix`, 101,653 updates) computing it
takes about 15 s and 15.9 million BDD nodes, and normalization then deletes every clause it has
produced, because a reachability clause of another instance is a subset of each.

`synthesize` therefore computes it only when it is needed (`Options::skip_covered`, on by
default; `analyze` always computes every instance, and `analyze_for_synthesis` is the function
`synthesize` works from):

1. **First round.** When some link weight or link existence depends on an update, a BGP task
   *defers* each waypoint instance that has a relaxed violation (section 9) and extracts the cover
   of that instead. Every other instance is computed exactly. With a static IGP graph the label
   DAGs are concrete, so nothing is deferred. An instance read by egress (section 9) is never
   deferred either: its violation needs no label DAG, and its clauses are exact clauses of that
   reading, which can cover deferred instances like any others.
2. **Cover check.** Let `E` be the clauses of the first round. A deferred instance is *covered*
   when every cube of its relaxed cover is a superset of some clause of `E`
   (`SubsumptionIndex`, section 5). Relaxed cubes are only asked about: they never enter the
   database and never count towards another instance's check.
3. **Second round.** The deferred instances that are not covered are computed exactly, one task
   per BGP task that has such instances, propagating only the classes they need. An instance
   whose relaxed cover had more cubes than `max_cubes_per_property` counts as not covered.

Why a covered instance can be dropped: its exact violation lies inside its relaxed violation,
which lies inside the union of the clauses of `E`. A sequence none of whose prefixes makes a
clause of `E` true therefore never violates the instance, whatever its own clauses would have
been. No clause of `E` contains the initial or the target state (an instance violated at a corner
contributes no clause), so a covered instance is safe at both corners and the list of unsafe
instances is that of `analyze`. The check is syntactic and one-sided: an instance whose violation
lies inside the union of `E` without each cube lying inside one clause is simply computed.

What is preserved and what is not:

- The clauses are true in exactly the states where some instance is violated, as those of
  `analyze`.
- Every instance that is not covered has a prime irredundant cover of its exact violation. A
  second-round task meets the updates in another order than the full task, so where a violation
  has several such covers it can get a different one. On the 6,000 random networks of the test,
  1,291 of them with a second round, every instance that kept clauses had the ones `analyze`
  gives it; the networks have at most 10 updates, so this says little about large violations.
- After normalization the rule sets can differ in both directions: the clauses of covered
  instances are gone, and a clause that only one of them subsumed stays. Either set of stringent
  rules can therefore be cyclic where the other is not. In the test this did not happen: 16 of
  the 6,000 networks are cyclic, the same 16 either way.
- The result does not depend on timing or on the thread count: both rounds run every task in a
  freshly reset context and merge in instance order.

Not every instance of the scenario above is covered. When the primary and the backup egress are
clients of one reflector, the reflector prefers the backup's client-learned route to the
primary's peer-learned one in the states where the backup's client session exists and the
primary's does not yet. No reachability clause contains that violation, so the instance goes to
the second round and contributes its own rule (smallest case: `fm2msrr` on `ring:6` with
`primary_prefix`: 4 instances deferred, 3 covered, and the rule "one of [rr-r0-r4] before the
last of [rr-r0-r5]").

## 11. `cursor-scenarios`

Builds `cursor_model::spec::Spec` values. Depends on `cursor-model` and `serde_json` only.

```rust
pub struct Rng { .. }                       // SplitMix64; `Rng::new(seed)`, `next_u64`, `below(n)`, `range(lo, hi)`, `shuffle`
pub struct Topology { pub names: Vec<String>, pub edges: Vec<(u32, u32)> }   // connected, simple, a < b, sorted
pub fn topology(spec: &str, seed: u64) -> Result<Topology, GenError>;
pub enum Scenario { Fm2Scrr, Scrr2Fm, Fm2Mcrr, Mcrr2Fm, Fm2Msrr, DoubleIgp, HalveIgp, Acquisition, Split }
pub struct Params { pub seed: u64, pub weight_max: u32, pub egresses: Option<usize>, pub clusters: Option<usize>,
                    pub flows: usize, pub shared_prefix: bool, pub primary_prefix: bool,
                    pub waypoints_only: bool, pub directed_updates: bool }
pub fn generate(scenario: Scenario, topo: &Topology, params: &Params) -> Result<Spec, GenError>;
pub struct Layout { pub reflectors: Vec<u32>, pub cluster_of: Vec<u32>, pub egresses: Vec<u32>,
                    pub primary_egress: Option<u32>, pub backup_egress: Option<u32>,
                    pub side_of: Vec<u8>, pub weights: Vec<u32> }
pub fn layout(scenario: Scenario, topo: &Topology, params: &Params) -> Result<Layout, GenError>;
pub fn primary_sources(lay: &Layout) -> Vec<u32>;
```

`Scenario` has `ALL`, `name()` and `FromStr` (names as in the table below). `Params` has `Default`.
`layout` returns the decisions `generate` builds on (reflectors, clusters, egress routers, sides,
weights), so that tests can state what an instance looks like without parsing it back.

### Topologies

| Spec | Meaning |
|---|---|
| `ba:<n>:<m>` | Barabasi-Albert preferential attachment: a clique on `m + 1` routers, then every new router attaches to `m` distinct existing routers chosen with probability proportional to degree |
| `ring:<n>`, `grid:<w>x<h>` | the obvious ones |
| `abilene` | the 11-router, 14-link Abilene backbone, built in |
| `gml:<path>` | Topology Zoo GML: `node [ id .. label ".." ]` and `edge [ source .. target .. ]` blocks, every other key ignored; self-loops and parallel edges dropped; only the largest connected component kept (the one with the smallest node id on ties) |

Router names are unique and deterministic: `r0`, `r1`, ... for generated topologies; for GML the
node label if it is non-empty and unique after replacing whitespace by `_`, otherwise `n<id>`.

### Common construction

- IGP weights: every link gets one weight, uniform in `1..=weight_max` (default 100).
- Egress routers: `egresses` distinct routers (default `max(2, n / 10)`, at most `n`), chosen by a
  partial shuffle and then sorted. Egress `e` announces its own prefix `p-<name of e>` with default
  attributes.
- `shared_prefix`: every egress also announces the prefix `shared`, all with default attributes,
  so that the IGP cost decides between them (hot potato).
- `primary_prefix`: the first egress (the *primary egress* `p`) also announces the prefix
  `primary` with `local_pref` 200 and the second (the *backup egress* `b`) with 100; no other
  router announces it. Fewer than two egress routers is a parameter error. See "Properties" for
  what is asked of it. This is the paper's "require the egress point to always be chosen"
  experiment (Fig. 9b): one preferred egress that must stay selected and one alternative that
  must not take over. Two announcers and not all of them, for two measured reasons: with `k`
  announcers the violation of reachability has on the order of `2^k` cubes, and equally preferred
  backups would be chosen between by IGP cost, which this option is not about (`shared_prefix`
  is).
- Reflectors: the `clusters` routers of highest degree (lower id on ties); one for the
  single-cluster scenarios. Default for the multi-cluster scenarios: `max(2, n / 20)`. Every other
  router belongs to the cluster of its nearest reflector (BFS hops; lower reflector id on ties).
- **Full mesh** (FM): a peer session between every pair of routers.
  **Cluster layout** (RR): a peer session between every pair of reflectors, and for every other
  router one client session to its reflector (`a` = reflector, `b` = client). Nothing else.
- Update names: `rm-<a>-<b>` removes a session, `add-<a>-<b>` adds a peer session,
  `rr-<reflector>-<client>` creates or converts to a client session, `peer-<a>-<b>` converts a
  client session to a peer session, `w-<a>-<b>` changes a link weight (`w-<a>-<b>` and `w-<b>-<a>`
  with `directed_updates`), `link-<a>-<b>` adds a link, `unlink-<a>-<b>` removes one. `a`, `b` are
  router names in ascending router id unless the name says reflector first.
- Order of updates in the file: by kind in the order the scenario lists them, inside a kind in
  ascending `(a, b)` router ids.

### Scenarios

| Name | Initial | Updates (one per item) | Target |
|---|---|---|---|
| `fm2scrr` | FM | `rr-` for every reflector-router session; `rm-` for every other session | RR, one cluster |
| `scrr2fm` | RR, one cluster | `add-` for every pair without a session; `peer-` for every client session | FM |
| `fm2mcrr` | FM | `rr-` for every reflector-client pair of the cluster layout; `rm-` for every session that the cluster layout lacks | RR |
| `mcrr2fm` | RR | `add-` for every pair without a session; `peer-` for every client session | FM |
| `fm2msrr` | FM | as `fm2mcrr`, then `w-` for every link whose endpoints are in different clusters: weight doubled | RR, cross-cluster weights doubled |
| `double-igp` | weights `w` | `w-` for every link: weight `2w` | weights `2w` |
| `halve-igp` | weights `2w` | `w-` for every link: weight `w` | weights `w` |
| `acquisition` | two networks A and B: no link between them, FM inside each | `link-` for every A-B link of the topology; `rr-` making every other router a client of the reflector (converting the session for A, adding it for B); `rm-` for every remaining mesh session | one network: RR with one cluster |
| `split` | the target of `acquisition` | `add-` for every pair inside A and inside B without a session; `peer-` for the client sessions inside A; `rm-` for the client sessions between the reflector and B; `unlink-` for every A-B link | two networks, FM inside each |

`fm2scrr` on `n` routers therefore has `n (n - 1) / 2` updates: one per session of the full mesh.

For `acquisition` and `split`, the sides come from two seeds, the two routers of highest degree:
side A is every router at most as far (BFS hops) from the first seed as from the second, side B the
rest. Both sides are then connected by their own links. The reflector is the first seed. Both
sides get at least one egress (if `egresses` is 1, use 2).

`double-igp` and `halve-igp` have no BGP at all (no sessions, no external routes).

### Properties

- BGP scenarios (all but the two IGP ones): `reachability` from every router to every prefix
  `p-..`, to `shared` and to `primary` when present. For `acquisition` and `split`, only to the
  prefixes `p-..` of egress routers on the router's own side; with `shared_prefix` or
  `primary_prefix` these two scenarios are rejected (`GenError`).
- `primary_prefix` adds `waypoint` properties "to `primary` via `p`" for every source that
  selects `p`'s route in both end configurations under the BGP model of section 9: every router
  `x != b` whose cluster (reflector included) contains `p` or does not contain `b`
  (`primary_sources`). The reasoning, with class 0 for eBGP- and client-learned routes and class
  1 for the rest:
  - full mesh: `p` and `b` each select their own route (class 0); every other router learns both
    at class 1 and takes `p`'s by local preference;
  - cluster layout, reflector `R`: with `p` in its cluster `R` selects `p` (local preference
    among class-0 routes, also when `R` is `b`); with `b` but not `p` it selects `b` (class 0
    against class 1); with neither it learns both from the other reflectors and selects `p`. A
    client other than `p` and `b` has no class-0 route and takes what its reflector reflects.

  `b` is excluded even where it would select `p` in the cluster layout (as a reflector with `p`
  as its client), because in the full mesh it selects its own route.
- `waypoints_only` (only together with `primary_prefix`, otherwise a parameter error): the
  instance asks for these waypoint properties and for no reachability property. Routers, links,
  sessions, announcements and updates are the same as without it. It is the instance for the
  reading of the paper's Fig. 9(b) in which only the waypoint is required: nothing else
  constrains the order, and nothing covers the waypoint instances (section 10).
- IGP scenarios: `flows` waypoint properties (default 1) between internal routers. Draw `(s, d)`
  at random; in the initial weights compute the shortest-path DAG from `s` to `d` and the routers
  that lie on every shortest path (its dominators); if there is one other than `s` and `d`, pick
  one at random as `via` and emit `waypoint {src: s, dst: d, via}`. Give up after `100 * flows`
  draws and return what was found (an error if nothing was). Scaling all weights by the same
  factor keeps every shortest path, so the target is safe as well. One flow by default because
  the stringent rules of different flows often contradict each other: over 20 seeds on six small
  topologies, 14 to 20 instances had acyclic stringent rules with one flow and 1 to 9 with five
  (README, "Limits").

The paper does not pin these details down; `acquisition` and `split` in particular are this
project's reading. Every choice is a parameter.

## 12. `cursor-cli`

```
cursor gen <scenario> --topology <spec> [--seed N] [--weight-max W] [--egresses K] [--clusters C]
                      [--flows F] [--shared-prefix] [--primary-prefix] [--waypoints-only]
                      [--directed-updates] [--pretty] [-o FILE]
cursor synth <FILE | -> [--threads N] [--no-ecmp] [--max-cubes N] [--max-nodes N]
                        [--no-skip-covered] [--egress-waypoints]
                        [--stats] [--rules] [--summary] [-o FILE]
```

`gen` writes the instance as JSON (compact unless `--pretty`) and a one-line summary to stderr
(routers, links, sessions, updates, properties, reflectors, egress routers).

`synth` reads an instance and writes JSON:

```json
{ "updates": 5, "rules": 3,
  "levels": [["rr-R1-R3", "rr-R2-R4"], ["rm-R1-R4", "rm-R2-R3", "rm-R3-R4"]],
  "sequence": ["rr-R1-R3", "rr-R2-R4", "rm-R1-R4", "rm-R2-R3", "rm-R3-R4"],
  "rule_list": [{"one_of": ["rr-R1-R3"], "before_last_of": ["rm-R2-R3"], "property": "reachability R2 -> prefix d"}],
  "stats": { } }
```

`rule_list` only with `--rules` (the normalized A-B rules: one of `one_of` must be applied before
the last of `before_last_of`), `stats` only with `--stats` (the engine's counters and phase times
plus the tool's own phases: read, parse, lower, synthesize, write; times in seconds). Everything
except `stats` is byte-identical for any `--threads`. `--summary` adds one tab-separated line on
stderr (`summary`, routers, updates, rules, levels, exit code, synthesis time), which
`scripts/sweep.sh` and `scripts/scale.sh` turn into their tables.

`--max-cubes` and `--max-nodes` are the two budgets of section 10 (`max_cubes_per_property`,
`max_bdd_nodes`); a run that exceeds one says which option raises it. `--no-skip-covered` turns
`skip_covered` off, so that every waypoint instance towards a prefix is computed exactly; the
order found is safe either way, the rules reported can differ (section 10). `--egress-waypoints`
turns `egress_waypoints` on: a waypoint towards a prefix that the waypoint router announces then
means "the source selects the waypoint as egress" (section 9). An order found with it is also
safe under the default reading; an instance can be unsafe at an end (exit code 3) under this
reading only.

Failures go to stderr as readable text with names, never ids: for an unsafe end configuration the
property instances and which end (the first 20, then a count); for cyclic stringent rules the
cycle and the property behind each step. Exit codes: 0 success; 3 the initial or target
configuration is unsafe; 4 the stringent rules are cyclic, so the level-based synthesis finds no
order (a safe order may still exist); 2 a usage error (clap's default); 1 anything else
(unreadable input, invalid model, a budget exceeded).

**Allocator.** The `cursor` binary sets mimalloc as its global allocator (feature `mimalloc` of
`cursor-cli`, on by default). Reading an instance allocates a string for every name in every
update and frees them all when the spec is dropped after lowering, and with the system allocator
that takes about as long as the parsing itself; part of its bookkeeping even surfaces later,
inside the first larger allocation of the engine. Only the tool is affected: the libraries, the
tests and the examples of the other crates use the system allocator. The price is a C compiler at
build time and a higher peak resident size, most on runs dominated by one large BDD arena (the
README has the measurements). `cargo build --release --no-default-features` builds the tool with
the system allocator; its output is byte-identical.

## 13. `cursor-testkit` and the test strategy

Test-only. Contains the one place where configuration states are enumerated.

- **Paper-literal symbolic references**: Alg. 1 to 3 (entry lists, PropagateRoute, MergeRoute,
  Bellman-Ford loop) and a pull-based evaluation of Eq. 6 over all in-edges in topological order.
  Compared with the executors inside one `Ctx`, so equal functions are equal handles.
- **Brute force for tiny instances** (at most 10 updates): for each of the `2^n` assignments build
  the concrete configuration, run plain Dijkstra and a plain BiNode evaluation, check each property
  instance, and compare with "some clause of that instance is true at this assignment".
- **Golden cases.**
  - Fig. 3 (links R1-R2 5, R1-R3 20, R2-R3 17; `u1`: R1-R3 becomes 10; `u2`: R1-R2 becomes 1),
    destination R1: R2 has cost 1 under `u2` and 5 otherwise; R3 has cost 10 under `u1`, 18 under
    `NOT u1 AND u2`, 20 under `NOT u1 AND NOT u2`.
  - Fig. 1 (R1..R4 in an iBGP full mesh, any connected static IGP; R3 announces `d`; updates
    `rm-R1-R4`, `rm-R2-R3`, `rm-R3-R4` remove those sessions, `rr-R1-R3` makes R3 a client of R1,
    `rr-R2-R4` makes R4 a client of R2; reachability from every router to `d`):
    R2 is violated exactly in `rm-R2-R3 AND NOT rr-R1-R3` (Table I). R4's violation has the primes
    `rm-R3-R4 AND rm-R1-R4 AND NOT rr-R2-R4`, `rm-R3-R4 AND NOT rr-R1-R3 AND NOT rr-R2-R4`,
    `rm-R3-R4 AND rm-R2-R3 AND NOT rr-R1-R3`; the last is subsumed by R2's clause. Levels: the two
    `rr-` updates first, then the three `rm-` updates.
- **Determinism**: identical `Output` (apart from `stats`) for 1 and 4 threads.
- **Scenario instances**: every scenario, in every parameter variant it accepts, on four small
  topologies. Each returned sequence is checked concretely at each of its `n + 1` prefixes (a
  walk along the sequence, linear in `n`). The IGP scenarios must succeed with one flow; a
  five-flow variant keeps the cyclic outcome exercised, and for small instances an exhaustive
  search then confirms that a safe order exists, so that a cycle caused by an unsafe network
  would not pass unnoticed. A separate test places the primary and the backup egress of
  `primary_prefix` in each position relative to the reflectors that the source rule
  distinguishes, asserting that each placement really occurs. Another asserts what the lazy
  pipeline must do there: in `fm2msrr` every deferred instance is covered and no IGP run happens
  when the two egresses are in different clusters or the primary one is a reflector, and
  otherwise some instance goes to the second round and has a clause of its own; the scenarios
  without weight changes defer nothing.
- **The lazy pipeline** (`tests/lazy.rs`), on random networks with a preferred and a backup
  egress (`BgpGenConfig::primary`) that mix session, route, weight and link updates. On 6,000 of
  them, `synthesize` with skipping on and off reports the same unsafe instances; where there are
  none, the clauses of the lazy pipeline are true in exactly the states where the brute force
  finds a violated instance (857,722 state checks), and each of the 9,206 sequences passes the
  concrete walk. The run has 2,059 deferred instances, 90 of them covered, and 10,493 waypoint
  instances towards prefixes that are not deferred. Further: identical output for 1 and 4
  threads on the 667 networks with deferred instances, also for the errors under tight node
  budgets; the same violations, as BDD handles in one manager, from label DAGs over all routers
  and from targeted ones (21,652 violations, 5,050 targeted runs); BGP tasks that pass the
  budget only in the property phase fail with `TaskTooLarge`; and a collection after an
  instance lets IGP tasks finish with the clauses of an unlimited run (155 runs).
- **The egress reading** (`tests/egress.rs`), on 6,000 networks of the same kind, each taken
  unfiltered, filtered to the instances that are safe at both ends under the default reading, or
  filtered to those safe under the egress reading. The reference is a brute force of the
  definition: in a configuration, an instance read by egress is violated iff its source is not
  the waypoint and selects a route announced at another router. `analyze`,
  `analyze_for_synthesis` and `synthesize`, with skipping on and off, report exactly the
  reference's unsafe instances; where there are none, their clauses are true in exactly the
  states where the reference finds a violated instance (1,102,814 state checks); in every state
  the default violation implies the egress one, and only instances read by egress differ; each
  of the 8,970 sequences passes the concrete walk under both readings. The run has 9,598
  instances read by egress, 485 of which differ from the default reading in some state and 268
  of which are unsafe at an end under the egress reading only. Further: the option is off by
  default and then counts nothing, and the output is identical for 1 and 4 threads on 1,685
  networks.
- **Waypoints only** (`tests/scenarios.rs`): `fm2msrr` with `primary_prefix` and
  `waypoints_only` on four small topologies, under both readings. With the egress reading every
  instance is read by egress, nothing is deferred, no IGP run happens and every rule mentions
  session updates only; each sequence found, under either reading, passes the concrete walk
  under both.
- **Concrete walk of larger orders** (`examples/walk.rs`, run by hand, not by the test suite):
  generates a scenario instance, runs `synthesize`, then builds each of the `n + 1`
  configurations along the returned sequence concretely and checks every property instance in
  it; `--reversed` walks the sequence backwards as a control. Each configuration is evaluated
  from scratch, so this is for instances of some tens of thousands of updates. The README gives
  the runs that were made.
- **Example instances** (`cursor-cli/tests/cli.rs`): the tool is run on the three files in
  `examples/`. `fig1.json` gives three rules and the two levels above. `triangle.json` (three
  routers, each update doubles one weight, waypoint R3 to R1 via R2) gives the levels `[c]`,
  `[a, b]`. `fig3.json`, the network of Fig. 3 with the waypoint R3 to R1 via R2, has that
  waypoint violated in both end configurations and exits with code 3.
