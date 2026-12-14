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
   (for example "Alg. 1, case 3"). No mention of AI tools or model names anywhere in the repo.
6. **Numeric conventions.** Router, update, prefix and link ids are dense `u32` indices. Link
   weights are `u32` in `1..=16_777_215`. Path costs are `u64`.

## 1. Crates

| Crate | Contents | Depends on |
|---|---|---|
| `cursor-bdd` | BDD engine (section 3) | nothing |
| `cursor-model` | JSON spec, lowered IR with guarded facts, validation (section 4) | serde, serde_json, smallvec |
| `cursor-rules` | clause database, A-B rules, stringent rules, levels, sequence check (section 5) | nothing |
| `cursor-core` | `sym`, `igp`, `fwd`, `bgp`, `pipeline` (sections 6 to 10) | bdd, model, rules, smallvec, rustc-hash, rayon, serde |
| `cursor-scenarios` | PRNG, topologies, the nine scenario generators (section 11) | model, serde_json |
| `cursor-cli` | `cursor gen`, `cursor synth` (section 12) | core, model, scenarios, clap, serde, serde_json |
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

pub type Var = u32;             // manager-local; a smaller index is closer to the root
#[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Lit { pub var: Var, pub positive: bool }

impl Manager {
    pub fn new() -> Self;
    pub fn reset(&mut self);                      // forget all nodes and variables, keep (bounded) allocations
    pub fn new_var(&mut self) -> Var;             // appended at the bottom of the order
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
  through `emit`, literals in ascending variable order, using a literal stack rather than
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
so the two can be compared (OxiDD's API has to be learned from its source under
`~/.cargo/registry/src`, since docs.rs is not reachable from this sandbox):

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

Tests: exhaustively over all permutations for random clause sets on up to 7 updates:
`check_sequence` agrees with the definition (no prefix of the sequence makes a clause true);
`normalize` does not change which permutations are accepted; when `synthesize_levels` succeeds,
every permutation that respects the stringent rules is accepted, including the produced sequence;
when it reports a cycle, no permutation respects all stringent rules.

## 6. `cursor-core::sym`

```rust
pub struct VarMap { .. }     // update id <-> manager-local variable, allocated on first use;
                             // reset must cost O(variables used), not O(number of updates)
pub struct Ctx { pub mgr: Manager, pub vars: VarMap, pub stats: TaskStats }
impl Ctx {
    pub fn reset(&mut self);
    pub fn lit(&mut self, u: UpdateId, positive: bool) -> Bdd;
    pub fn presence(&mut self, p: Presence) -> Bdd;          // Always: TRUE; Before(u): NOT v_u; After(u): v_u
    pub fn cube_to_clause(&self, cube: &[bdd::Lit], out: &mut Vec<rules::Lit>);
}
pub struct Sym<V> { .. }     // SmallVec of (value, guard): values distinct, guards disjoint and non-empty
pub struct Cand<K, V> { pub key: K, pub val: V, pub guard: Bdd }
pub fn sweep<K: Ord, V: Copy + Eq>(mgr: &mut Manager, cands: &mut [Cand<K, V>], out: &mut Sym<V>);
```

`sweep` sorts the candidates by key (the key must be a total order, including the tie-break) and
walks them once: `g = cand.guard AND NOT taken`; skip if empty; add `g` to the entry for `cand.val`;
`taken = taken OR g`; stop when `taken` is TRUE. This is MergeRoute (Alg. 2) and `f_sel` (Eq. 6).

## 7. `cursor-core::igp`: symbolic Dijkstra

Computes, for one destination `d` and all configuration states at once, every router's distance to
`d` and its shortest-path next hops. It replaces the Bellman-Ford fixpoint of Alg. 3 and produces
the same distances.

```rust
pub struct Label { pub node: RouterId, pub cost: u64, pub guard: Bdd, pub edges: Range<u32> }
pub struct LEdge { pub link: LinkId, pub next: u32 /* label index */, pub guard: Bdd }
pub struct LabelDag {
    pub dest: RouterId,
    pub labels: Vec<Label>,                  // in creation order: nondecreasing cost; labels[0] is (d, 0, TRUE)
    pub edges: Vec<LEdge>,                   // next hops; `next` always refers to an earlier label
    pub by_node: Vec<SmallVec<[u32; 2]>>,    // label indices per router, ascending cost
    pub settled: Vec<Bdd>,                   // OR of a router's label guards = states in which it reaches d
}
```

A label says: in the states of `guard`, `node`'s distance to `d` is exactly `cost`. An edge says:
in the states of its guard (a subset of the label's guard), forwarding over `link` to the label
`next` is a shortest path. Under ECMP several edges of one label may overlap.

```
hi[x] = concrete Dijkstra distance to d using only links present in every state, each at its
        largest weight (infinite if there is no such path)
push (cost 0, node d, guard TRUE, via none)
loop:
    pop every queued item with the smallest (cost, node); call them the batch
    new = FALSE
    for item in batch, in ascending link id:
        g = item.guard AND NOT settled[node]
        if ECMP is off: g = g AND NOT new          // one next hop per state
        if g is FALSE: continue
        record edge (item.link, item.from_label, g)
        new = new OR g
    if new is FALSE: continue
    create label (node, cost, new) owning the recorded edges; settled[node] = settled[node] OR new
    if every requested target router has settled == TRUE: stop
    for each directed link x -> node:
        if settled[x] is TRUE: continue
        for each (w, presence) in link.weights:
            if cost + w > hi[x]: continue           // can never be x's minimum (upper-bound pruning)
            g = new AND presence_guard; if g is FALSE: continue      // Alg. 1 cases 1 to 3
            g = g AND NOT settled[x];   if g is FALSE: continue
            push (cost + w, x, g, via (link, this label))
```

Why labels are final: weights are at least 1, so when `(cost, node)` is popped every item that
could give `node` a cost of at most `cost` has already been popped; projected onto a single state
this is Dijkstra's algorithm. `settled[node]` at the time of the pop is exactly the set of states
where `node` is strictly closer, so `guard AND NOT settled` is the set where this cost is the
minimum, and overlapping items in one batch are equal-cost next hops.

With no dynamic link the same code runs with every guard TRUE and, thanks to the bound, pushes
only shortest-path edges; there is no separate concrete implementation.

Heap entries are ordered by `(cost, node, insertion counter)` so runs are deterministic.

## 8. `cursor-core::fwd`: properties over a label DAG

Paths are never enumerated; Eq. 7 and Eq. 8 become dynamic programs over `labels` in creation
order (which is topological, because edges point to earlier labels).

- **Reachability** of `d` from `s`: violated in `NOT settled[s]`.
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

Every property instance yields one violation BDD `viol`. Then:

1. `eval_uniform(viol, false)` true: the initial configuration violates the property, report
   `InitialUnsafe`. `eval_uniform(viol, true)` true: `TargetUnsafe`. In both cases no order exists.
2. `isop(viol)`; each cube becomes one clause (through `Ctx::cube_to_clause`) with the property
   instance's index as provenance. More cubes than `Options::max_cubes_per_property` is an error.

Never OR violation BDDs of different instances together.

## 9. `cursor-core::bgp`

### Route Multiplexing Graph (built once, independent of the prefix)

Two nodes per router: `best(i)` and `dbest(i)` (the best route among those learned from eBGP and
from clients). Edges, each carrying the presence of the session fact that creates it:

- always: `dbest(i) -> best(i)`;
- peer session between `a` and `b`: `dbest(a) -> best(b)` and `dbest(b) -> best(a)`;
- client session, `b` a client of `a`: `best(a) -> best(b)` and `dbest(b) -> dbest(a)`.

Topologically sort it once (Kahn). A cycle is an error naming the routers on it: the paper's model
assumes a DAG.

### Routes, classes, tasks

Prefixes with identical sets of external facts (router, attributes, presence) form one **class**.
Inside a class a route is identified by the index of its external fact; its egress is that fact's
router. Classes with the same set of egress routers form one **task**, so the label DAGs towards
those egress routers are computed once per task, in the task's own manager. Nothing is passed
between managers.

### Propagation (push-based)

Seed `dbest(e)` with each external route at `e`, guarded by its presence. Visit RMG nodes in
topological order; a node with an empty inbox is skipped. At a visited node, select (below), store
the result, and for every out-edge push each `(route, guard AND edge presence)` that is not empty
into the target's inbox. Routers with nothing to announce cost nothing.

Selection at a node of router `i` is `sweep` over the inbox with this key, smaller is better:

1. class: 0 for everything in `dbest(i)`'s inbox and for the candidate arriving at `best(i)` from
   `dbest(i)`; 1 for candidates arriving at `best(i)` from peers and route reflectors (BiNode:
   client- and eBGP-learned routes win);
2. `u32::MAX - local_pref`; 3. `as_path_len`; 4. `origin`; 5. `med`;
6. 0 if the egress is `i` itself (learned over eBGP here), else 1;
7. IGP cost from `i` to the egress (0 if the egress is `i`);
8. egress router id; 9. route index.

A route is a candidate at `i` only in states where `i` can reach its egress in the IGP. Expand each
inbox entry `(route, g)` by the labels of `i` in the label DAG towards the route's egress: one
candidate per label with that label's cost in the key and guard `g AND label.guard`. With a static
IGP there is one label with guard TRUE.

Two algebras over the same traversal:

- **Presence**: one BDD per node (has any route), joined by OR, no label DAGs. Used when every
  property instance of the class is reachability, no update adds or removes a link, and the static
  IGP graph lets every router reach every egress of the class.
- **Selection**: `Sym<route index>` per node, as described. Used otherwise.

### Properties for external destinations (Eq. 9)

For source `i` and a class, with `best(i)` as `Sym<route>`:

- reachability: violated where no route is selected;
- waypoint `via`: OR over routes `r` of `selected(r) AND avoid(i)` in the label DAG towards
  `egress(r)` (the path ends at the egress, so `via == egress(r)` is satisfied);
- multi-path `k`: complement of the OR over routes of `selected(r) AND (i has k paths to egress(r))`.

Then the same corner checks and cover extraction as in section 8.

Model limits to keep (documented, not fixed): MED is compared across all neighbours; an iBGP
session exists whenever it is configured, without requiring IGP reachability between its
endpoints; external routes are guarded inputs at egress routers.

## 10. `cursor-core::pipeline`

```rust
pub struct Options { pub threads: usize, pub ecmp: bool, pub max_cubes_per_property: usize }
pub struct Output {
    pub levels: Vec<Vec<UpdateId>>, pub sequence: Vec<UpdateId>,
    pub clauses: ClauseDb, pub instances: Vec<PropertyInstance>, pub stats: Stats,
}
pub enum Error { Model(..), RmgCycle{..}, InitialUnsafe{..}, TargetUnsafe{..}, TooManyCubes{..}, NoStringentOrder{..} }
pub fn synthesize(net: &Network, opts: &Options) -> Result<Output, Error>;
pub fn analyze(net: &Network, opts: &Options) -> Result<Analysis, Error>;   // clauses per instance, before synthesis; used by tests
```

1. **Slice** from the model alone. Group property instances by task: internal destination `d`
   (one IGP task per `d`, with the instance sources as early-exit targets), or prefix class (BGP
   tasks as in section 9). If no update adds or removes a link, internal reachability cannot change:
   answer those instances with one static connectivity check and no task.
2. **Run tasks** under rayon, each on a thread-local `Ctx` that is `reset` between tasks. Collect
   per-task clause buffers in task order.
3. **Merge** into one `ClauseDb`, `normalize`, `synthesize_levels`, `sequence`, `check_sequence`.

Errors report the property instance (and for `NoStringentOrder` the cycle with the instances behind
its clauses). `Stats` has counters only (tasks, labels, heap pushes, pruned pushes, BDD nodes
created, peak nodes, cache lookups and hits, cubes, clauses before and after normalization, levels)
plus wall time per phase; nothing in `Output` other than `stats` may depend on timing or threads.

## 11. `cursor-scenarios`

Builds `cursor_model::spec::Spec` values. Depends on `cursor-model` and `serde_json` only.

```rust
pub struct Rng { .. }                       // SplitMix64; `Rng::new(seed)`, `next_u64`, `below(n)`, `range(lo, hi)`, `shuffle`
pub struct Topology { pub names: Vec<String>, pub edges: Vec<(u32, u32)> }   // connected, simple, a < b, sorted
pub fn topology(spec: &str, seed: u64) -> Result<Topology, GenError>;
pub enum Scenario { Fm2Scrr, Scrr2Fm, Fm2Mcrr, Mcrr2Fm, Fm2Msrr, DoubleIgp, HalveIgp, Acquisition, Split }
pub struct Params { pub seed: u64, pub weight_max: u32, pub egresses: Option<usize>, pub clusters: Option<usize>,
                    pub flows: usize, pub shared_prefix: bool, pub primary_prefix: bool, pub directed_updates: bool }
pub fn generate(scenario: Scenario, topo: &Topology, params: &Params) -> Result<Spec, GenError>;
```

`Scenario` has `ALL`, `name()` and `FromStr` (names as in the table below). `Params` has `Default`.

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
- `primary_prefix`: every egress also announces the prefix `primary`; the first egress (the
  *primary egress*) with `local_pref` 200, the others with 100. See "Properties" for what is asked
  of it. This is the paper's "require the egress point to always be chosen" experiment (Fig. 9b).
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
- `primary_prefix` adds `waypoint` properties "to `primary` via the primary egress" for every
  source that selects the primary egress in both end configurations under the BGP model of
  section 9. By construction these are the routers `x` that are not themselves a non-primary egress
  and whose cluster (in the cluster layout) either contains the primary egress or contains no
  egress at all. The reason: a router always prefers its own eBGP-learned route, and a reflector
  always prefers a client-learned route over one from another reflector.
- IGP scenarios: `flows` waypoint properties (default 5) between internal routers. Draw `(s, d)`
  at random; in the initial weights compute the shortest-path DAG from `s` to `d` and the routers
  that lie on every shortest path (its dominators); if there is one other than `s` and `d`, pick
  one at random as `via` and emit `waypoint {src: s, dst: d, via}`. Give up after `100 * flows`
  draws and return what was found (an error if nothing was). Scaling all weights by the same
  factor keeps every shortest path, so the target is safe as well.

The paper does not pin these details down; `acquisition` and `split` in particular are this
project's reading. Every choice is a parameter.

## 12. `cursor-cli`

```
cursor gen <scenario> --topology <spec> [--seed N] [--egresses K] [--clusters C] [--flows F]
                      [--shared-prefix] [--weight-max W] [-o FILE]
cursor synth <FILE | -> [--threads N] [--no-ecmp] [--stats] [-o FILE]
```

`synth` writes JSON: `levels` and `sequence` as update names, the number of rules, and `stats` when
asked. Exit codes: 0 success; 2 the stringent rules are cyclic; 3 the initial or target
configuration is unsafe; 1 anything else.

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
