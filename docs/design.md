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
| `cursor-scenarios` | PRNG, topologies, the nine scenario generators, `fm2mcrr-rehome` and the Clos refresh (section 11) | model, serde_json |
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
    pub fn node_count_capped(&self, f: Bdd, cap: usize,
                             scratch: &mut OrderScratch) -> usize;  // min(node_count, cap)
    pub fn isop(&mut self, f: Bdd, emit: impl FnMut(&[Lit])) -> Bdd;
    pub fn isop_small(&self, f: Bdd, emit: impl FnMut(&[Lit]))
        -> Option<(usize, usize)>;                            // (cubes, nodes); None above six variables
    pub fn isop_bounded(&mut self, f: Bdd, max_cubes: usize, max_nodes: usize,
                        emit: impl FnMut(&[Lit])) -> Result<usize, CoverStop>;
    pub fn isop_bounded_with(&mut self, f: Bdd, max_cubes: usize, max_nodes: usize, gc: CoverGc,
                             emit: impl FnMut(&[Lit])) -> Result<usize, CoverStop>;
    pub fn import(&mut self, src: &Manager, f: Bdd) -> Bdd;     // same variable numbering
    pub fn import_with(&mut self, src: &Manager, f: Bdd,
                       scratch: &mut OrderScratch) -> Bdd;      // import, buffers in scratch
    pub fn var_weights(&self, f: Bdd, scratch: &mut OrderScratch,
                       out: &mut Vec<(Var, f64)>) -> usize;     // weights of the support; nodes of f
    pub fn import_ordered(&mut self, src: &Manager, f: Bdd, var_map: &[Var], max_nodes: usize,
                          scratch: &mut OrderScratch) -> Option<Bdd>;   // renamed, any order
    pub fn set_node_limit(&mut self, limit: Option<usize>);    // default None
    pub fn node_limit(&self) -> Option<usize>;
    pub fn overflowed(&self) -> bool;
    pub fn reset_to_new(&mut self);               // reset, and tables back to their default sizes
    pub fn gc(&mut self, roots: &mut dyn FnMut(&mut dyn FnMut(&mut Bdd)));
    pub fn stats(&self) -> Stats;                 // nodes created, peak nodes, cache lookups and hits
}
pub enum CoverStop { TooManyCubes, TooManyNodes }
pub struct CoverGc { pub min: usize, pub grow: usize }    // default: COVER_GC_MIN, COVER_GC_GROW
pub struct OrderScratch;               // buffers of var_weights, import_ordered, import_with, node_count_capped
pub const ISOP_SMALL_VARS: usize = 6;
```

Requirements:

- **Canonical form.** Equal functions have equal handles. With complement edges this needs one
  normalization rule (for example: the then-edge is never complemented); pick one, document it, and
  test canonicity directly.
- **Variable order.** A new variable goes above all existing ones (the newest variable is the
  root-most). Guards grow by conjunction with literals of variables they do not mention yet, very
  often brand new ones; with the new variable on top that is a single node, with the new variable
  at the bottom it would copy the guard. The correctness of code outside this crate must not
  depend on the order. Its size does: the IGP executor fixes a static order by allocating the
  variables it expects in a chosen sequence before a run, first allocated at the bottom, last
  allocated on top (section 7, "Variable order").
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
- **Node limit and overflow state.** `set_node_limit(Some(n))` bounds `num_nodes()` (terminal
  included) by `n`; the limit survives `reset` and `gc`. An operation that needs a new node while
  the arena holds `n` nodes (or at the capacity of the handle encoding) creates none and puts the
  manager into the overflow state (`overflowed()`). In that state every operation returns
  promptly: the node constructor returns FALSE, and the recursions of `and`, `restrict` and
  `isop` test the flag after a cache miss or at entry and unwind without recursing or caching.
  Every result computed since the overflow is meaningless, but every handle is valid, so `gc`
  still works. `reset` (and `reset_to_new`) is the only way out. Without a limit, passing the
  capacity panics, as before. The cost on the hot path is one well-predicted branch on the miss
  path of `and`; the capacity test of the node constructor replaces the former assertion.
- **`import`.** Copies a function of another manager with the same variable numbering: collects
  its nodes (time and memory proportional to the function, not to the source manager), sorts
  them by index, which puts children first, and rebuilds each with the reduce-and-hash-cons
  step. No Boolean operation is needed because the order is the same, so an empty manager
  afterwards holds exactly the nodes of the function. Missing variables are allocated.
  `import_with` does this with the node set, the sorted order and the positions of an
  `OrderScratch` (the collection of `var_weights`) and allocates nothing once the scratch has
  grown; `import` is `import_with` with a scratch of its own, for callers that import once.
- **`isop_small`.** `isop` for a function of at most `ISOP_SMALL_VARS` = 6 variables, without
  creating a node and with `&self`: it emits exactly the cubes of `isop(f)`, in the same order
  with the same literal order, and returns the number of cubes and the nodes of `f` (terminal
  included); `None`, having emitted nothing, for a function of more variables. The nodes of
  `f` are collected depth-first into fixed-size arrays on the stack; the traversal stops at the
  first node that carries a seventh distinct variable (and, as a guard, past 63 inner nodes,
  more than a function of six variables can have), so on a large function the answer costs a
  handful of node visits. The `j`-th smallest variable of the support is bit `j` of a minterm
  index; a `u64` truth table per node is computed bottom-up in index order (children first;
  the regular terminal is TRUE, a complemented edge negates the table), and the recursion of
  `isop` runs on the tables: the variable of a call is the highest one on which `L` or `U`
  depends, cofactors are masks (`0xAAAA…`, `0xCCCC…`, `0xF0F0…`, …) and shifts, and the three
  calls come in the order of `isop`, so the cubes do too. A truth table is a representation of
  the finished violation, not an evaluation of a configuration. No manager table is read or
  written beyond the nodes of `f`, and nothing is allocated.
- **`node_count_capped`.** `min(node_count(f), cap)`, by a depth-first walk that stops once
  `cap` nodes are known, with a node set in the scratch that is emptied by clearing only the
  slots it filled: time O(min(nodes, cap)), no allocation once the scratch has grown.
- **Bounded cover extraction.** `isop_bounded(f, max_cubes, max_nodes, emit)` is `isop` for a
  manager that holds nothing else the caller needs (in practice: a reset manager into which `f`
  was imported). It emits exactly the cubes of `isop(f)`, in the same order with the same
  literal order, and returns their number. It stops at once with `TooManyCubes` when cube
  `max_cubes + 1` would be emitted. It collects garbage during the recursion: the handles that
  are live across a recursive call (the four cofactors, then the two sub-covers; at most five
  per frame) are kept on an explicit root stack and read back after the call, and at the entry
  of a call, when the manager holds more than a threshold, the manager is collected with that
  stack and the call's two operands as the only roots. The threshold starts as if a collection
  had left the nodes held at the start, and after a collection that leaves `live` nodes it is
  `min(max(MIN, GROW * live), max_nodes)`, so that the cost of the collections is amortized
  over the nodes created between them. The extraction gives up with `TooManyNodes` when a
  collection leaves more than seven eighths of `max_nodes` live or when the manager overflows
  its limit. Every handle of the manager other than the constants is invalid afterwards.
  `isop_bounded_with` takes `MIN` and `GROW` explicitly (`CoverGc`); the tests use
  `MIN = 0, GROW = 1`, which collects at nearly every call. The defaults (`COVER_GC_MIN`,
  `COVER_GC_GROW`) were chosen by measurement on generated inputs whose run is dominated by
  cover extraction. The recursion has no memo table: measured, only about 10% of its
  sub-problems repeat.
- **`var_weights`.** For every variable `x` in the support of `f`, its weight
  `sum over the nodes v of f labelled x of reach(v) * |dens(hi(v)) - dens(lo(v))|`, where
  `dens(g)` is the fraction of all assignments that satisfy `g` and `reach(v)` the probability
  that the path of a uniformly random assignment, followed from the root, passes `v` (1 at the
  root; each node passes half of its value to each child, summed over the parents). The weight
  is a lower bound of the influence of `x` on `f` (the probability that flipping `x` changes
  `f`), equal to it when at every node labelled `x` one cofactor implies the other, so on
  monotone functions; on parity it is 0 for every variable but the lowest. Complementing a node
  does not change `|dens(hi) - dens(lo)|`, so the pass works on regular nodes. One pass: the
  nodes of `f` are collected into an open-addressing set in the scratch buffers and sorted by
  index (children first, a fixed order whatever the traversal), the densities are computed
  bottom-up and `reach` top-down; time O(nodes · log), memory proportional to the nodes of `f`
  plus one word per variable up to its top one, never to the manager. Every node keeps its
  fraction of ones and its fraction of zeros (a complemented edge swaps them; `1 - x` is never
  computed), and the difference is taken on the side whose two values are smaller, so that a
  cube of 80 literals and its complement both get their weights `2^-79` exactly. `reach`
  halves per level and underflows to 0 about 1,070 levels below the root; the variables that
  occur only that deep get weight 0, and a caller that breaks ties by position keeps them in
  their relative order at the bottom. Returns the number of nodes of `f`.
- **`import_ordered`.** Builds the function `f` of another manager with each source variable
  `v` renamed to `var_map[v]` (injective on the support; the order may change arbitrarily),
  bottom-up over the nodes of `f`. The image of a node labelled `v` is
  `if x then image(hi) else image(lo)` with `x = var_map[v]`, which can lie anywhere relative
  to the variables of the two images; one recursion over the pair of images computes it: while
  the pair's top level is above `x` it descends into both cofactors and rebuilds the node of
  that level, once both lie below `x` it makes the node of `x` (`mk_level`). It never needs a
  general Boolean operation, because neither image depends on `x`. The pair is normalized so
  that the then-image is regular (complementing both complements the result), and results are
  memoized in a lossy direct-mapped table in the scratch buffers keyed by
  `(level of x, then-image, else-image)`, with at least twice as many entries as `f` has nodes
  (1 Ki to 4 Mi, cleared per call); a lost entry costs time only. With the identity map every
  node is made directly and the result is that of `import`. Returns `None` as soon as the
  manager holds more than `max_nodes` nodes or overflows its node limit (checked on every memo
  miss), leaving it in an unspecified state that the caller resets. Variables up to the
  largest image are allocated.
- **`reset_to_new`.** `reset`, and the unique table and the cache back to their default sizes,
  so that the manager behaves like a new one with the same limit (its counters excepted). The
  cover manager uses it, so that the node counts of an extraction, and with them where it
  collects and whether it gives up, depend only on the function and not on earlier extractions.

Tests (a truth-table reference lives in the test code, not in the library):

- canonicity and every operation against truth tables: all pairs of functions over 3 variables
  exhaustively; random expression trees over up to 16 variables;
- `isop`: cover equals `f`; each cube implies `f`; dropping any literal breaks that; dropping any
  cube breaks equality. All functions over 4 variables, random functions over up to 12;
- `gc` and `reset`: handles keep their truth tables across `gc`; a reset manager behaves like a
  new one.
- node limit: a sequence of operations that passes the limit sets the flag, never exceeds the
  limit and returns; `gc` in the overflow state does not panic; after `reset` the same sequence
  under a larger limit gives the functions of a manager without limit.
- `import` and `isop_bounded`: for all functions of four variables and random functions up to
  twelve variables, `isop_bounded` after `import` into a second manager, with a collection at
  nearly every call, emits the cube sequence of `isop`; `TooManyCubes` exactly when the cover
  has more than `max_cubes` cubes, after emitting the first `max_cubes`; `TooManyNodes` for a
  function too large for `max_nodes` and on overflow; `import` preserves the function and its
  node count. Every import of these tests runs through `import_with` (one scratch for all) as
  well and gives the handle and the nodes of `import`; so do sequences of imports into managers
  that hold earlier functions.
- `isop_small`: cube for cube and literal for literal the sequence of `isop`, with the counts,
  for every function of 0 to 4 variables, 20,000 random functions each of 5 and 6 variables and
  their complements, parity, thresholds, all 729 cubes over six variables and their
  complements, and supports scattered over 48 variables in a manager that holds other
  functions; `None` and nothing emitted for parity of 7 to 40 variables, random functions of
  seven scattered variables, a cube of seven literals and a function of hundreds of nodes; the
  node count and the counters of the manager are unchanged by every call.
- `node_count_capped`: equal to `min(node_count, cap)` for caps from 0 to above the size, with
  the scratch shared with `var_weights` in between.
- `var_weights`: on random functions of up to 10 variables (tables, expressions, monotone
  expressions and their complements), equal to the definition evaluated by brute force (the
  path of every assignment followed through the public cofactors, densities counted over the
  truth tables), at most the exact influence, equal to it on monotone functions, one entry per
  variable of the support and none outside; parity; cubes of 80 literals of either polarity
  and their complements, to full precision.
- `import_ordered`: the renamed function point by point and as the handle that Shannon
  expansion gives in the destination, for all permutations of up to 5 variables (all functions
  of up to 3 variables, random ones above) and random permutations up to 12 variables, some
  spread over twice as many destination variables; into a manager that already holds functions;
  two nodes with the same children under different variables; the identity map gives the
  handle and the node count of `import`; `None` under a small `max_nodes` (on a function that
  is linear in one order and exponential in the other), at once for a manager already over it,
  and under a node limit, with the overflow flag; a reset recovers.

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

### Exact synthesis on the A-B rules

When the stringent graph has a cycle, an order may still satisfy every A-B rule. Deciding that is
NP-complete in general (two rules, "one of `{b, c}` before the last of `{a}`" and "one of `{a}`
before the last of `{b, c}`", say that `a` lies between `b` and `c`: Betweenness, which is
NP-complete), so the fallback is an exact search: a decomposition and a greedy order settle what
they can, and then by default the greedy order goes on from its dead ends and learns a new A-B
rule at each (the learn search, `AbSearch::Learn`, below), or a lazy SMT solver (a CDCL SAT core
with acyclicity of the chosen edges as the theory, `AbSearch::Solver`) gets only the rules that
neither settles. The solver also takes over a component on which the learn search reaches
`max_dead_ends`.

```rust
pub struct AbOptions { pub max_conflicts: u64,           // 0: no limit
                       pub search: AbSearch,             // default Learn
                       pub max_dead_ends: u64,           // learn search, per component; 0: no limit
                       pub threads: usize }              // large inputs; 0: available parallelism
pub enum AbSearch { Solver, Learn }
pub struct AbStats {                                     // all deterministic counters
    pub rounds: u32, pub components: u32, pub component_updates: u64, pub component_clauses: u64,
    pub largest_updates: u64, pub largest_clauses: u64, pub initial_order_valid: u32,
    pub decisions: u64, pub propagations: u64, pub conflicts: u64, pub theory_conflicts: u64,
    pub restarts: u64, pub learnt_clauses: u64, pub deleted_clauses: u64,
    pub rule_updates: u64, pub rules: u64, pub solver_components: u32, pub solver_rounds: u64,
    pub solver_rules: u64, pub solver_updates: u64,
    pub settled_rules: u64, pub candidates: u64,                  // both searches
    pub learn_components: u32, pub dead_ends: u64, pub learnt_rules: u64,
    pub learnt_a_updates: u64, pub learnt_b_updates: u64, pub proof_rules: u64,
    pub handoffs: u32, pub learn_rounds: u64, pub activated_rules: u64,
    pub mirrored: u32,                                            // the learn search
}
impl AbStats { pub fn graphs(&self) -> u64; }            // 1 + (settled_rules > 0) + candidates
pub struct AbOrder { pub levels: Levels, pub stats: AbStats }
pub enum AbError {
    Malformed { clause: usize },
    UpdateOutOfRange { clause: usize, update: UpdateId },
    Unsatisfiable { clauses: Vec<usize>, minimal: bool, stats: Box<AbStats> },
    Budget { stats: Box<AbStats> },
}
pub fn synthesize_ab(db: &ClauseDb, num_updates: usize, opts: &AbOptions) -> Result<AbOrder, AbError>;
pub fn levels_from_order(db: &ClauseDb, order: &[UpdateId], num_updates: usize) -> Result<Levels, CheckError>;
pub fn write_smt2<W: Write>(db: &ClauseDb, num_updates: usize,
                            name: &dyn Fn(UpdateId) -> String, out: &mut W) -> io::Result<()>;
```

Input handling is that of `synthesize_levels`: a clause with both polarities of one update is
ignored, a clause without a positive or without a negative literal is `Malformed`, and the
database need not be normalized. `synthesize_ab` accepts any rule set; on one whose stringent
graph is acyclic it returns the levels of `synthesize_levels`. The budget counts conflicts, not
time, so the outcome does not depend on the machine. A conflict at decision level 0 completes a
proof and is reported as `Unsatisfiable` even when it is one beyond the limit. The counters of
`Unsatisfiable` are those of the search that found it; shrinking the subset is not counted.
The error carries the counters in a box, so that a `Result` of it stays small.
`AbTuning` and `synthesize_ab_tuned` are hidden from the documentation; they switch the steps
below on and off (`decompose`, `guided`, `lazy`, `lazy_batch`, `collapse`, `pair_limit`,
`prop_limit`) and set the solver's parameters (`restart_unit`, `reduce_first`, `reduce_inc`,
`compact_always`; the defaults are those below) for the tests and measurements, and give the
same verdicts in every setting.

The counters form a funnel, from the input to what the solver sees: `rule_updates` and `rules`
(updates in some rule and rules, ignored clauses left out); `components`, `component_updates`
and `component_clauses` (what the decomposition leaves, which goes to the greedy order);
`initial_order_valid` (components the greedy order settles); `solver_components`,
`solver_rounds`, `solver_rules` and `solver_updates` (components on which the solver ran, its
runs, the rules it was given, each counted once per component, and their distinct updates).

Both searches also count the **dependency graphs on all updates** that they explore before the
order, or before the proof that there is none. `graphs()` is the stringent graph (the one that was
found cyclic), plus the decomposed graph when the decomposition settled a rule (`settled_rules`:
its updates lie in different components, or peeling placed one of them first or last; without
such a rule the decomposed graph is the stringent one), plus `candidates`: the candidate orders of
all updates tried after the decomposition. The first irreducible component starts the first
candidate (the other components' first orders belong to the same candidate); then each solver
round that returns an order adds one, and so do, under the learn search, each dead end that is
neither the proof nor the last one allowed, each round (a full order that breaks a rule not
active yet) and the first order of the mirrored direction. An input settled by the
decomposition explores 2 graphs; one settled by the first greedy order 2 or 3.

**Decomposition.** The strongly connected components of the stringent graph (`N -> hub -> P`,
Tarjan's algorithm with an explicit stack; component ids in completion order, so descending id
is topological) are placed in topological order. A rule whose updates are not all in one
component is then satisfied whatever happens inside the components: if its hub is alone in a
component, all of `N` is in earlier and all of `P` in later components; if the hub is in a
component `S` with some `u` of `N` outside `S`, `u` comes before all of `S` and every `P` update
is in `S` or after it (symmetrically for `P`). Only internal rules remain, and those of different
components share no update. Conversely the restriction of any valid order to one component
satisfies its internal rules, since an A-B rule depends only on relative positions. So the rule
set has an order iff every component's internal rules have one, and the components are solved
independently. Dropping the settled rules can disconnect a component; it is decomposed again,
until each component is irreducible (a component in which every hub is internal is irreducible
at once). From the second pass on, the ends of a component are peeled first, in linear time: an
update in no `P` of an unsatisfied rule can be applied first, and one in no `N` of an
unsatisfied rule can be applied last. Neither move loses an order (applying such an update first
cannot make a clause true; the second is the same argument on the reversed order with `N` and
`P` swapped), and each satisfies the rules the update is in, which can free more updates.
Without peeling, re-decomposition reaches the same components one step of such a cascade per
pass, which is quadratic on long chains. The first pass does not peel, so that an acyclic rule
set keeps the order of `synthesize_levels`. Work items (emit, decompose, solve) are kept on an
explicit stack; `rounds` is the deepest nesting of passes.

**Encoding.** Inside an irreducible component each rule gets a hub node and one Boolean variable
per edge `u -> hub` (`u` in `N`) and `hub -> w` (`w` in `P`), with two Boolean clauses: some
in-edge and some out-edge is chosen. The theory requires the chosen edges to be acyclic. A
chosen acyclic edge set has a topological order, which puts some `N` update before the hub and
the hub before some `P` update, so it satisfies every rule; conversely a valid order chooses, per
rule, the edge from the earliest `N` update and the edge to the latest `P` update. A rule with a
single `N` or a single `P` update, or with `|N| * |P|` at most 16, is encoded by its pairs
instead, as in the SMT-LIB form: one Boolean clause over edges `u -> w`. Pair edges are shared by
every rule that has the pair, so a learnt fact about a pair holds for all of them, and cycles are
shorter.

**Solver.** A CDCL SAT core in the usual form: clauses in one flat arena, two watched literals
with blockers, first-UIP learning with recursive minimization, VSIDS with a binary heap (ties to
the smaller variable), phase saving, Luby restarts (unit 100), and removal of learnt clauses by
LBD (first after 2,000 conflicts, interval growing by 300; clauses with LBD at most 2 and clauses
that are the reason of an assignment stay), with compaction of the arena. The search stops as
soon as every original clause has a true literal; unassigned edges are then left out. The theory
keeps a topological order of the chosen edges by the Pearce-Kelly algorithm: inserting an edge
that points backward reorders only the affected region, and a cycle is found by a breadth-first
search, which gives the shortest cycle and so a short conflict clause (the negated edges of the
cycle). Edges are kept as stacks per node, so backtracking pops them. The theory also propagates:
after inserting `x -> y` it collects the nodes reachable from `y` and those reaching `x` (at most
64 nodes on each side) and sets false every unassigned edge from the first set to the second,
since it would close a cycle. Its explanation (the path through `x -> y`) is stored only while
the assignment lives.

**Guided start.** Before the solver, a greedy order is built by the safe-prefix rule: with `A` the
applied updates, applying `u` is unsafe iff some unsatisfied rule has `u` as its last unapplied `P`
update. Updates in no unsatisfied `P` go first (smallest id first); among the rest the greedy
prefers the update that satisfies most rules, then the one in fewest unsatisfied `P`, then the
smallest id. Each unsatisfied rule watches two of its unapplied `P` updates, as the solver watches
two literals of a clause: a step visits only the rules that watch the update it applies, each of
which watches another unapplied `P` update if it has one, and otherwise has found its last one,
which is now blocked. If the greedy never gets stuck, its order is valid and is the answer for the
component. Otherwise it is the first candidate of the lazy rules below. A solver run is guided by
its candidate: the initial topological order is the candidate with each hub right after the
earliest update of its `N`, and the edges from the earliest `N` update and to the latest `P` update
start with saved phase true and are decided first.

**Lazy rules.** The solver does not get a component's rules up front. It starts from a candidate
order (the greedy one; the index order with `guided` off) and no rule. Each round lists the
rules that the candidate violates (not `min pos(N) < max pos(P)`) and that the solver has not
been given; if there is none, the candidate is the answer. Otherwise the `lazy_batch` (8)
smallest of them, by `|N| * |P|` and then by index, are added, the solver runs on the rules
added so far, guided by the candidate, and the theory's final order restricted to the updates is
the next candidate. Every update of the component is a theory node in every round, also when no
added rule mentions it, so that it keeps its place in the candidate: the dynamic order moves only
what an inserted edge forces to move. Each round adds at least one rule, so the loop ends. Both
exits are exact: an answer is checked against every rule of the component, and when the added
rules admit no order, neither does the component. The solver is rebuilt each round; learnt
clauses are not kept. In the evaluation of the README (`scripts/fallback.sh`, 363 generated
inputs with cyclic stringent rules) the solver was given at most 316 rules of one input, and
3,386 of the 582,538 rules that lie in cyclic components in total. With `lazy` off the solver
gets every rule of the component at once.

**The learn search.** With `AbSearch::Learn`, the default, a component whose greedy order is stuck
is searched without the solver, by the greedy order itself: it is Kahn's algorithm on the A-B rules.
With stringent rules an update waits for all of its predecessors and Kahn's loop fails on a cycle;
with A-B rules an update `u` is *blocked* only while some unsatisfied rule has `u` as its last
unapplied `P` update and none of its `N` applied, and then `u` waits for any one of that rule's
`N` updates. The search runs the loop on a growing set of *active* rules, as the solver search
adds its rules lazily, and when it fails it goes back only as far as it must, as a CDCL solver
backjumps. `Active` keeps, per active rule, the number of its `N` updates applied and the number
and XOR of its unapplied `P` updates, so that applying or undoing an update costs one visit of
each active rule it occurs in, and the updates each blocks follow from them:

1. **Start.** The loop starts where the greedy order got stuck: its applied prefix, with the
   blocker of each update left (the fewest `P` updates, then the fewest `N` updates, then the
   lowest index: small `P` sides make small learnt rules) as the only active rules. The
   *reference order* is the greedy order: its prefix, then the updates left in ascending order.
   Every update left is blocked, so the first step is a dead end (step 4).
2. **The next update** is the first one in the reference order that is neither applied nor
   blocked, except that an update in the `N` of unsatisfied learnt rules goes first when one is
   available: the one in the most of them, then the earliest in the reference order
   (`AbTuning::learnt_first`, on by default; see below).
3. **A full order: a round.** Kahn's loop applies no blocked update, so when every update is
   applied the order satisfies every active rule. It is checked against the rules that are not
   active (watched pairs, below); if it breaks none, it is the component's order. Otherwise at
   most 8 of the broken rules become active, those with the fewest pairs (`|N| * |P|`, then the
   index; a later check finds the others again if the order then still breaks them), the full
   order becomes the reference order, and the loop goes back to just before the latest `P`
   update of the new rule that the order breaks earliest: there that rule blocks it. Each round
   (`learn_rounds`) activates rules for good, so there are at most as many rounds as rules.
4. **A dead end and its earliest doomed prefix.** When every update left is blocked, the search
   looks for the shortest prefix of the applied updates that already makes a dead end certain. A
   blocker `c` of an update `u` left blocks `u` in every prefix that holds the other `P` updates
   of `c`, since none of its `N` is applied; let `from(c)` be the length of the shortest such
   prefix. A prefix of length `t` is *doomed* when a nonempty set `K` of the updates left has, for
   each `u` in `K`, a blocker `c_u` with `from(c_u) <= t` and `N(c_u)` inside `K`: after it no
   update of `K` can ever be applied. Doom grows with `t` and the dead end itself is doomed, so
   one sweep down from the dead end finds the shortest doomed prefix: as `t` falls, a blocker
   stops counting once its `from` exceeds `t` or an update of its `N` escapes, and an update
   escapes once none of its blockers counts; the sweep stops before every update left has
   escaped. Each update of the greatest doomed `K` there gets one blocker (`from <= t`, `N`
   inside `K`; the fewest `P` updates, then the fewest `N` updates, then the lowest index,
   learnt rules after the component's).
5. **Knots.** The **waiting graph** on `K` has an edge `u -> a` for each `a` in `N(c_u)`. Every
   node has an edge (`N` is not empty) and none points to itself (`N` and `P` are disjoint), so
   the graph has a sink strongly connected component of two or more updates: a **knot**, whose
   updates wait only for each other. (Deadlock detection draws the same line: requests that need
   all of their resources deadlock on a cycle, requests that need any one of them on a knot.)
   Tarjan's algorithm finds the sink components.
6. **A new A-B rule.** From every knot `K` the rule "one of `K` before the last of `B`" is
   learnt, with `B` the union of `P(c_u)` minus `u` over `u` in `K`: all applied, the latest at
   position `t - 1` (were it earlier, a shorter prefix would be doomed). Every safe order
   satisfies it: let `u` be the first update of `K` in the order; `c_u` holds, so some `a` in
   `N(c_u)` comes before the last update of `P(c_u)`; `a` lies in `K` and so after `u`, hence the
   last update of `P(c_u)` is after `u`, is not `u`, and lies in `B`. The argument uses only the
   rules `c_u`, which are recorded as the learnt rule's premises. The doomed prefix breaks the
   learnt rule (all of `B` applied, none of `K`), and the loop goes back to just after the second
   latest update of `B` (to the empty prefix when `B` has one update): there the learnt rule
   blocks the latest update of `B`, as a CDCL solver backjumps to the level at which its learnt
   clause becomes unit. With several knots it goes back to the earliest of these points.
7. **The proof.** If some knot has an empty `B` (every knot has when `t` is 0), its updates wait
   for nothing that is applied: the first of them in any order breaks its rule, so no order
   exists. The proof is the knot's blockers, each learnt rule replaced by its premises down to
   original rules (`proof_rules` counts them); it is shrunk like the solver's subset below. A
   plain stringent cycle is the special case in which every blocker has a single `P` update.

The applied prefix never breaks an active rule: Kahn's loop applies no blocked update, and the
step back after a round or a dead end undoes what breaks a new rule. Each dead end learns a rule
that its doomed prefix breaks, so no later prefix is that doomed prefix, and the earlier rules
allowed it, so every dead end has a doomed prefix of its own. There are finitely many sequences
of updates and at most as many rounds as rules, so the search ends, with an order (checked
against every rule, as always) or with a proof.

**Watched pairs.** A full order is checked only where it can break something new. Each rule that
is not active is watched by a pair `(a, b)`, `a` in `N` and `b` in `P`, that the last checked
order has in the right order (the rule's earliest `N` update and its latest `P` update there): an
order that keeps `a` before `b` satisfies the rule. A check looks at the rules whose pair the new
order inverts and at those not watched yet; a broken rule that a round leaves inactive waits for
the next check. The forward direction starts with every rule that its greedy prefix satisfied
watched by the pair that satisfied it (an `N` update applied while a `P` update was not), so its
first check looks only at the others; the mirrored direction starts from the forward one's
pairs. The pairs are the buckets of a `k * k` table, for components of at most 2,048 updates;
larger ones check every rule that is not active. The solver watches two literals per clause for
the same reason.

**Both directions.** The reverse of a safe order is a safe order of the mirrored rules, `(P, N)` for
every rule `(N, P)`: with `pos'(u) = k - 1 - pos(u)`, `min pos(N) < max pos(P)` reads `min pos'(P) <
max pos'(N)`. A search on the mirrored rules builds the order from its last update back. The greedy
order is built front to back, and a mirror image is a different problem for it (`halve-igp` inputs
are the mirror images of `double-igp` ones; README, "The fallback on the A-B rules"). So the learn
search also runs the mirrored direction, once the forward one looks lost: after 64 dead ends in a
component, or one per 4,096 literals of its rules when that is more. It starts from its own greedy
order (one more candidate; `mirrored` counts these components; a valid greedy order is the answer,
reversed), and the two directions then take turns, a step each: to the next full order or dead end.
Each has its own active and learnt rules. The start costs a greedy pass over every rule of the
component, and from then on the forward direction gets half the steps, so it starts later on a large
component. Measured on the 263 corpus inputs that need a dead end, timed in one process with the
starts interleaved (the least of 9 runs each): without the mirrored direction three of them reach
1,000 dead ends and the solver (`double-igp` on Geant2012 and `halve-igp` on Ntelos, both with 20
flows and seed 0, and `halve-igp` on `ba:50:2` with 50 flows and seed 14), and starting it after 32
dead ends instead took about 4% more time in all, 6% more on the 16 slowest inputs.

**Learnt rules first.** Step 2 puts first the updates that satisfy unsatisfied learnt rules
(`AbTuning::learnt_first`, on by default; off, the next update is the first available one in the
reference order, and a learnt rule only blocks, like any other). A learnt rule asks for one update
of its knot before the last of `B`; as one more blocking rule it would only hold the latest update
of `B` back, and the loop would tend to meet almost the same knot again. The two rankings differ
only after a first dead end; `cursor-testkit/examples/learn_ranking.rs` compares them on the corpus
inputs that need one.

The search is exact on its own, and exponential in the worst case, as any exact method must be.
After `max_dead_ends` dead ends in one component, both directions together (`cursor synth`:
1,000), it learns nothing from the last one and hands the component to the solver, with the
forward direction's applied prefix, then the updates left in its reference order, as the first
candidate of the lazy rules (`handoffs`); learnt rules follow from the original ones and are not
handed over. A proof found at the last dead end allowed is still a proof. Every learnt fact is
itself an A-B rule over update names, so a proof reads as rules, unlike a learnt clause over edge
variables. The CDCL solver does the same kind of work in graph terms:

| CDCL | In graph terms |
|---|---|
| decision | choose an edge `a -> b` (or `a -> hub`, `hub -> b`) for a rule |
| unit propagation | a rule with one edge left forces that edge |
| theory conflict | the chosen edges form a cycle |
| learnt clause | these edges cannot all be chosen together |
| backjump | undo the choices that led there |

The learn search takes three of its techniques over in its own terms: rules added lazily (the
rounds), watched literals (the watched pairs) and the backjump to the point where the learnt fact
first applies (to just after the second latest update of `B`).

Both searches run the decomposition and the first greedy order identically, so an input that
these settle gets the same order and counters under either. Counters of the learn search:
`learn_components` (components it ordered after at least one dead end, without the solver),
`dead_ends` (both directions), `learnt_rules`, `learnt_a_updates` and `learnt_b_updates` (the
sizes of their `N` and `P` sides, summed), `proof_rules`, `handoffs`, `learn_rounds`,
`activated_rules` (the rules that rounds activated; the blockers it starts from are not counted)
and `mirrored`. `shrink` runs with the search it was given.

Measured on the 2,834 corpus inputs with cyclic stringent rules (`eval/eval.py learn`, both
searches on each input; the tables are in the README, "The fallback on the A-B rules"): the
verdicts agree on every input. The decomposition settles 1,920 (2 graphs) and the first greedy
order 651 (2 or 3 graphs), identically under both searches. The learn search settles all 63 inputs
that reach the solver under the solver search by learning (median 10 graphs, at most 427), after at
most 389 dead ends, and hands none to the solver; the 200 proofs take a median of 5 graphs and at
most 339. In one run per input it takes at most 32 ms on an input (the solver search at most
68 ms), and 0.34 s against 0.72 s on the 263 inputs that need a dead end; timed side by side, the
median of three rounds each, 324 ms against 667 ms (README, "The two searches timed side by
side"). Its first version, which went back to the empty state after every dead end and ran Kahn's
loop again over every rule of the component (26 to 39 ms a pass with 41,660 to 71,951 rules),
handed two inputs over (after 27 s and 40 s, against 0.11 s and 0.20 s with the solver search) and
took more than 1 s on six inputs. The current version is the default (`AbOptions`, the pipeline's
`Options` and `cursor synth`); `AbSearch::Solver` keeps the solver search. On the Clos refresh
(section 11), outside the corpus, it reaches `max_dead_ends` on every fabric of 32 pods or more
and hands the component to the solver, and it is slower than the solver search on most fabric
sizes (README, "A data-center change").

Over the whole corpus (`eval/eval.py corpus-learn`: the 28,802 inputs whose analysis gave rules,
again under the learn search, in its first version, which went back to the empty state after every
dead end), the stringent rules order 19,172 of the 19,200 BGP inputs (1 graph;
the decomposition orders the other 28, 2 graphs) and 6,796 of the 9,602 IGP inputs; of the other
IGP inputs 1,976 explore 2 graphs, 665 explore 3 and 165 more than 3. The fallback takes under
10 ms on 2,639 of the 2,834 inputs with cyclic stringent rules. The 480 other inputs, whose
analysis hit a budget or the time limit in the corpus run, stop before there are rules here too
(`--undecided`). The tables by flow count and the figure of synthesis time against the number of
updates are in the README.

**Levels.** A valid order fixes levels by `levels_from_order`: with `pos` from the order, each
rule keeps these edges of its stringent rule:

1. `N' = { u in N : pos(u) < min pos(P) }`; if not empty: `N' -> hub -> P`;
2. else `P' = { w in P : pos(w) > max pos(N) }`; if not empty: `N -> hub -> P'`;
3. else `argmin pos(N) -> hub -> argmax pos(P)`.

Every kept edge points forward in the order, so the kept graph is acyclic, and each rule keeps an
`N` update before all its kept `P` updates, so every linear extension satisfies every rule. The
graph is layered as in `synthesize_levels`. When the order respects every stringent rule, case 1
keeps all of them and the levels are those of `synthesize_levels`. An order that is not a valid
permutation gives the error of `check_sequence`. With at most 128 updates `synthesize_ab` gathers
the kept edges of all rules as one relation over the updates (the updates that some rule keeps
after `u` through its hub, a bit set per update) in one pass over the rules, and takes the
longest chains on the updates alone: a chain only goes through hubs, and a hub's value is the
largest value of its kept `P` updates, so the levels are the same.

**Large inputs.** With at most 128 updates every rule also keeps its `N` and its `P` as bit sets,
which the decomposition, the peeling and the levels read. A pass over all the rules of an input
with at least 2^18 literals runs on several threads, one per 2^17 literals, at most 8 and at most
`AbOptions::threads` (`cursor synth --threads`; 0: the available parallelism): building the rules
(each thread takes a run of clauses with about the same number of literals: when every clause lists
distinct updates in increasing order and has both sides, a clause's place in the flat array is its
place in the database; otherwise the build runs on one thread), copying a component's rules into
its local update ids for its search, and gathering the kept edges of the levels (one relation per
thread, joined by union). Each thread writes its own part of the output, so the result is the same
for any number of threads; a unit test forces 2 to 4 threads on small inputs and compares every
result with that of one thread.

**Unsatisfiable subset.** When a component has no order, the error names a subset of its rules
that has no order on its own: the rules the solver was given, or the rules behind the learn
search's proof. It is shrunk by chunked deletion: drop a chunk, solve the rest with
decomposition and solver, keep the deletion if the rest is still unsatisfiable (and continue from
the unsatisfiable component that solve reports, which can be smaller), and halve the chunk size
down to one. A completed pass with chunk size one leaves a minimal set (`minimal: true`): each
remaining rule was needed for a superset of the final set. Shrinking is bounded by
`min(10 * conflicts + 100,000, remaining budget)` conflicts and by the size of the inputs it
solves (updates plus literals, summed over the attempts, at most 64 times the component's size
plus `10^8`); when a bound runs out the current set is returned with `minimal: false`.

**SMT-LIB.** `write_smt2` writes the rules as a `QF_IDL` script: one integer per update that
occurs in a rule (its position), with `name(i)` in a comment, and per rule the disjunction of
`x_u < x_w` over `u` in `N` and `w` in `P`. The script is satisfiable iff an order exists, so any
external solver can check the built-in search. Rules are written in database order, declarations
in ascending update id; the output is streamed.

Tests use fixed hand-written cases and rule sets of generated networks only:

- unit tests in `sat.rs` and `acyclic.rs` on fixed cases (the Luby sequence, three pigeons in two
  holes, an implication chain; a three-edge cycle is found and refused, an order survives the
  removal of an edge, propagation refuses the edge that closes a cycle);
- `tests/ab.rs`: `levels_from_order` on fixed cases (the three cases of the rule, every
  permutation of a small cyclic rule set, an order that respects every stringent rule), input
  errors under both searches, the learn search on hand-traced rule sets with their exact
  counters and graph counts (two rules that wait for each other: a proof at the first dead end,
  2 graphs; a rule set whose only valid order needs one learnt rule: 3 graphs; three rules that
  need three dead ends and two learnt rules before the proof: 4 graphs; the hand-over after one
  dead end on both; three rules whose valid orders never put an update of the first rule's `N`
  before all of its `P`, so that a search restricted to that form would find none), and a golden
  SMT-LIB file;
- `cursor-testkit/tests/fallback.rs`: 24 inputs from the scenario generators with the parameters
  of `cursor gen` (`double-igp` and `halve-igp` on `abilene` and `ba:50:2` with 20 and 50 flows,
  and `fm2msrr --primary-prefix --waypoints-only` on `ba:100:3`), analysed as `cursor synth` does;
  every input has cyclic stringent rules. The rule counts are fixed in the test, and each step is
  reached on some input and asserted through the counters: the decomposition alone, the greedy
  order, the solver finding an order, and no order. Orders pass `check_sequence` in ascending,
  reversed and rotated order inside each level, and a concrete walk at every prefix. On Abilene
  (14 updates) the verdict equals an exhaustive search over all 2^14 configurations. Reported
  conflicting rules have no order by a search over orders of the updates they involve, and when
  `minimal`, every set with one rule less has one. Each step switched off in turn (and all three
  of `decompose`, `guided` and `lazy`) gives the same verdicts. The generated inputs need at
  most a few conflicts, so with the default parameters the solver never removes a learnt
  clause. Two more settings therefore combine eager parameters (restart unit 1, a removal after
  every conflict, compaction after every removal) with the settings in which the solver has
  the most conflicts (`lazy` off; all three off on the inputs of at most 10,000 rules): the
  same verdicts, and over these runs 485 conflicts, 192 restarts and 249 removed learnt clauses
  (both asserted positive, so that the test fails if these paths stop being reached). With
  `CURSOR_Z3` set to an SMT solver binary, its verdicts on the output of `write_smt2` agree on
  every input. Under the learn search every input gets the same verdict, its orders pass the
  same checks (walk and exhaustive comparison included) and its conflicting rules have no order;
  the decomposition does the same work, inputs settled by the decomposition or the first greedy
  order get the same levels and counters, the inputs on which the solver runs need dead ends
  (and learnt rules) instead, those without an order end with a knot that waits for nothing
  applied (one of them after a learnt rule, so that premises are unwound), no input is handed
  to the solver, and the graph count is the stringent graph, the decomposed one and one
  candidate per pass. With the decomposition off (whole rule sets, up to 40,403 rules), with
  one dead end allowed (the hand-over, asserted reached) and with `learnt_first` off the
  verdicts are the same. On one more corpus input (`halve-igp` on `ba:50:2`, 50 flows, seed 10,
  3,160 rules) both rankings find an order without a hand-over, the learnt-first one with fewer
  dead ends (10 against 25). The same file checks the pipeline's use of the search under both
  searches (section 10).

`cursor synth --summary --stats --smt2 FILE` (section 12) prints the funnel counters and the
conflicting rules with the property instances they come from, and writes the rules as SMT-LIB;
`--fallback-search solver` selects the solver search (the learn search is the default).

## 6. `cursor-core::sym`

```rust
pub struct VarMap { .. }     // update id <-> manager-local variable, allocated on first use
                             // (or ahead of use, to fix an order); reset costs O(variables used)
pub struct Ctx { pub mgr: Manager, pub vars: VarMap, pub stats: TaskStats, .. }   // one per worker thread
impl Ctx {
    pub fn new(num_updates: usize) -> Ctx;
    pub fn reset(&mut self);                                 // between tasks: manager, variables, counters
    pub fn lit(&mut self, u: UpdateId, positive: bool) -> Bdd;
    pub fn presence(&mut self, p: Presence) -> Bdd;          // Always: TRUE; Before(u): NOT v_u; After(u): v_u
    pub fn cube_to_clause(&self, cube: &[bdd::Lit], out: &mut Vec<rules::Lit>);
    pub fn set_node_budget(&mut self, max_nodes: usize);    // hard limit 2 * max_nodes on both managers
    pub fn node_budget(&self) -> usize;                     // usize::MAX until set
    pub fn emit_clauses(&mut self, viol: Bdd, provenance: u32, limit: usize, db: &mut ClauseDb) -> Result<usize, CoverError>;
    pub fn set_cover_order(&mut self, order: CoverOrder);   // default Weight; kept by reset (section 8)
    pub fn set_small_covers(&mut self, on: bool);           // default on; kept by reset
    pub fn last_cover(&self) -> CoverReport;                 // what the last emit_clauses did about the order
}
pub enum CoverError { TooManyCubes { cubes: usize, limit: usize }, TooManyNodes { limit: usize } }
pub enum CoverOrder { Same, Weight }
pub struct CoverReport { pub nodes: usize, pub small: bool, pub rebuilt: bool,
                         pub rebuilt_nodes: Option<usize>, pub used: bool, pub rebuild_time: Duration }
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

A variable is allocated by the first `lit` or `presence` call for its update and goes on top of
the order (section 3). Whoever calls `lit` first therefore decides the order: without anything
else it is the order of first use, the newest update on top. In a run with targets the IGP
executor calls `lit` for the updates it predicts before it starts, in the boundary order of
section 7, so that the order
is static for the run; updates it meets without having predicted them are still allocated on
first use, on top. Nothing in this module depends on the order; the clauses leave it sorted.

`emit_clauses` first tries `Manager::isop_small` on the violation (unless `set_small_covers(false)`;
`Options::small_covers`, `cursor synth --no-small-covers`), under either `CoverOrder`: a
violation of at most six variables gets the cubes of `isop` in the run's order directly, the
cubes past the cube limit are counted and dropped, a count over the limit is `TooManyCubes` with
the same effects as on the other path (`stats.cubes` grows by `limit + 1`, nothing reaches the
clause database), and the cover manager is not touched. `stats.small_covers` counts these
violations and `CoverReport::small` marks them. On BGP inputs nearly every violation takes this
path (generated `fm2msrr` on `ba:1000:3`: 99,397 violations of 3 to 9 nodes over 2 to 5
variables), where an import into the cover manager and a bounded extraction there cost about
1.4 and 1.3 microseconds per violation.

Besides `mgr`, a context owns a second manager used only by `emit_clauses` (section 8). Its
variables are numbered like those of `mgr`, so the cubes it emits translate through the same
`VarMap`, except after a rebuild in the weight order, whose cubes translate through the
inverse of the rebuild's map (one update per variable of the cover manager). `set_node_budget` gives both managers the hard limit `2 * max_nodes` (saturating) and
`emit_clauses` the bound `max_nodes` for the extraction; a context that is never given a budget
(tests, examples) has no limit.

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
pub enum VarOrder { FirstUse, #[default] Boundary }
pub struct IgpOptions { pub ecmp: bool, pub max_nodes: usize, pub collect: bool, pub order: VarOrder }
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
instances that exceed the budget, so collecting buys little there. The run also fails when the
manager has reached its hard node limit (section 10, "The node budget"), checked next to the
budget and once more when the run ends.

### Variable order

The guards of a run are the same Boolean functions under every variable order, but their size is
not, and on IGP inputs the order decides most of the time and memory of a run (and of the
properties and covers that read its guards). With first-use allocation (section 6) the variables
come in the order the run meets them, which on a large graph interleaves updates of distant parts
of the network. `IgpOptions::order` selects between that order (`FirstUse`) and a static order
computed before the run (`Boundary`, the default). Right after the cost bounds (`hi`, corridor)
are known, and only if the run has at least one target and some link of the graph is dynamic:

1. **Prediction.** `lo[y]` is the concrete distance from `y` to `d` with every link at its
   smallest weight, over the same graph (in `run_within`, links with an end outside the node set
   are ignored). A weight entry `(w, p)` of a link `x -> y` with `p` not `Always` is predicted iff
   `y` can get a label (`y = d`, or `lo[y]` finite and `lo[y] <= bound[y]`) and
   `lo[y] + w <= bound[x]`, where `bound` is the bound the run prunes with. This is the push rule
   of the run with every cost replaced by its lower bound, so every update the run meets is
   predicted. The converse need not hold, but on the generated inputs of the tests the two sets
   were equal.
2. **Corridor graph.** Vertices are the graph's nodes. Going through the links in ascending link
   id and their weight entries in order, the first predicted entry of an update that has no
   variable yet adds the edge `{x, y}` labelled with that update; later entries of the same update
   are ignored. An update on several links is thus represented by its first link only, a
   heuristic. Variables that already exist (in a BGP task, from earlier runs) keep their place.
3. **Vertex sequence** (`order::BoundaryOrder`). The destination first, if it has an edge; then
   repeatedly the unprocessed vertex with at least one edge and the smallest key
   `(delta, rest, id)`. The boundary is the set of vertices with at least one processed and at
   least one unprocessed edge; `rest` is the vertex's number of unprocessed edges and `delta` the
   change of the boundary size if it were processed now: +1 per unprocessed edge to a vertex
   without a processed edge and with more than one edge, -1 per unprocessed edge that is the last
   unprocessed edge of a boundary vertex, and -1 if the vertex itself is on the boundary.
   Processing a vertex makes all its edges processed. Each selection step looks at every
   remaining vertex and its edges, so the sequence costs O(V * E) on the corridor graph.
4. **Emission.** When a vertex is processed, its edges that are not processed yet are emitted
   ordered by: other end already has a processed edge first, then other end id, then edge index.
5. **Allocation.** `ctx.lit(u, true)` for the emitted updates in reverse emission order, so that
   the destination's updates are allocated last and are on top of the order. Nothing is allocated
   when fewer than two updates are predicted.

Why a small boundary helps: the run grows its labels outward from `d`, and a label guard of a node
far from `d` depends on the updates near `d` only through the distances they produce at the edge of
the explored region. Read from the top of the order, the guard first branches on the updates near
`d`; once those are fixed, what matters for the rest of the order is only the state they leave at
the boundary between the processed and the unprocessed part of the corridor. A BDD has at most as
many nodes per level as there are distinct such states, so keeping the boundary small at every
step of the sequence keeps the guards small. The order is a heuristic: it can be worse than first
use on some runs, and `FirstUse` remains available as the alternative
(`Options::igp_order`, `cursor synth --igp-order`). Both orders are deterministic (no hash-map
iteration, no timing), and the clauses derived from either describe the same functions; the
covers, and with them the normalized rule lists, may differ, because a function has several
irredundant prime covers. Measured on generated `double-igp` inputs on `ba:100:3` with five
flows, the peak of a task went from 46.1 to 6.1 million nodes (seed 0) and from 33.2 to 3.0
million (seed 1).

**Only runs with targets.** A run without targets (`targets = &[]`: in a BGP task, the runs on
the connectivity graph and the runs of the egress selection, `reach` and `ensure_dag` in
`bgp.rs`, where several destinations share one manager) allocates on first use under `Boundary`
as well. The connectivity and IGP tasks of the pipeline always pass their sources as targets. Its
guards serve every node of the graph, not the corridor of a few sources, and in a BGP task the
runs towards different destinations share one manager, whose order the first run's boundary
order would fix for all of them. Measured with the build before this rule, all with the default
node budget, on generated inputs, `--igp-order boundary` against `first-use`:

- Runs without targets, egress selection: `fm2msrr --shared-prefix` on `ba:60:2`, `ba:70:2`,
  `ba:80:2`, `ba:90:2`, `ba:100:2`, `ba:80:3`, `ba:90:3`, `ba:100:3`, seeds 0 to 2, with the
  property of the shared prefix replaced by "at least one path" so that the selection by IGP
  cost is exact (6 to 10 runs per task). 22 of the 24 inputs finish under both orders (two
  exceed the node budget under both). First use has the smaller peak in 16 of the 22; the peaks
  sum to 40.8 million nodes with first use and 57.4 million with the boundary order; the largest
  difference is `ba:80:3` seed 1 with 5.5 against 16.6 million nodes (1.4 s against 5.4 s).
  With `--max-nodes 134217728`, `ba:100:3` seed 0 finishes in 24 s with first use (peak 83.0
  million nodes) and exceeds that budget after 57 s with the boundary order.
- Runs without targets, connectivity: `acquisition` on `ba:450:3` (45 runs): 1.62 million nodes
  created with first use, 2.98 million with the boundary order.
- Runs with targets: `fm2msrr --primary-prefix --no-skip-covered` on `ba:450:3` (one targeted
  run): 3.9 s and a peak of 5.6 million nodes with the boundary order, 10.0 s and 8.3 million
  with first use.

So the boundary order is applied where it was measured to pay off, the runs with targets (the
label DAGs of IGP tasks and of BGP properties), and `FirstUse` and `Boundary` give the same
guards, node for node, in every run without targets. `boundary_order()` still computes the
prediction of a run without targets, for measurements.

The run is not the only place where nodes are created: the dynamic programs of section 8 and the
conjunctions with route guards follow it (cover extraction runs in a separate manager). The
pipeline therefore checks the budget again after every finished instance (section 10).
`collect_keeping(ctx, dag)` is the collection for that point: the guards of the label DAG are the
only roots, and every other handle becomes invalid.

`run_within` is the same executor on the subgraph induced by a node set. The pipeline uses it with
the block-cut tree of the graph of all links that exist in some state (`cursor-core::blocks`):
every simple `s`-`d` path, in every state, stays in the blocks on the tree path from `s` to `d`, so
a run on those blocks' nodes gives the same labels for `s` and its forwarding paths. Waypoint
instances are further decided statically (waypoint an endpoint or an articulation point on the
chain: never violated; outside the chain with no chain link changing existence: violated
everywhere) or reduced to "waypoint `a -> b`" inside the one block that holds the waypoint, when no
other chain block has a link that changes existence. The module documentation gives the proofs.

### Refinement of the update set

A run gives a variable to every update whose link lies in the cost corridor of its targets. Most
of them never decide anything a target reads: on `double-igp ba:100:3` the labels of the targets
depend on 40 to 60 percent of the 147 to 250 updates of a run. Refinement (`run_refined`,
`Options::igp_refine`, on by default; the IGP tasks of the pipeline use it, connectivity and BGP
tasks do not) runs the executor on a graph that has variables only for a set `keep` that grows
until it suffices:

```rust
impl Graph { pub fn freeze_from(&mut self, base: &Graph, keep: &[bool]) -> usize; }  // frozen links
pub fn run_refined(ctx: &mut Ctx, g: &Graph, dest: u32, targets: &[u32], nodes: Option<&[u32]>,
                   opts: &IgpOptions, scratch: &mut IgpScratch, out: &mut LabelDag)
                   -> Result<u32, TaskTooLarge>;                                       // runs made
pub fn used_updates(dag: &LabelDag, g: &Graph, targets: &[u32], num_updates: usize) -> Vec<UpdateId>;
```

1. `keep` is empty.
2. **Frozen view.** Every link with a weight entry guarded by an update outside `keep` becomes a
   static link: one entry, its smallest weight, present in every state. Other links, node and
   link ids and the incoming and outgoing lists are those of `g`.
3. The context is reset (its counters and its node limit are kept) and the executor runs on the
   view, with `run` or `run_within` semantics and the same options. The view has variables only
   for updates in `keep`; its bounds and its boundary order are computed on the view.
4. **Use test**, structural, no BDD operation: from every label of every target (every label when
   there are no targets) follow the next hops, each label once; for each next hop visited, every
   update of the weight entries of its link *in `g`* that is not in `keep` is added to `keep`.
5. If nothing was added, the label DAG of this round is the result; otherwise go to 2. After 32
   rounds that added updates, the last round runs on `g` itself (the unrefined run). A graph
   without a dynamic link costs one run and no walk; a round in which no link is frozen is the
   unrefined run and ends the loop.

**Why it is exact.** Fix an assignment of the updates in `keep` and any assignment of the others,
and call the configuration it gives the true graph. Every link weighs at least as much in the true
graph as in the view (a missing link weighs infinitely much), and exactly as much if it is not
frozen; so every true distance is at least the view's. When the use test adds nothing, no
forwarding path of the view from a target uses a frozen link, so each such path costs the same in
the true graph: the targets' distances, and those of every node on these paths, are equal in
both. With ECMP, a shortest path of the true graph from a target is a path whose cost in the view
is at most its true cost, that is the view's distance, so it is a shortest path of the view, and
conversely each shortest path of the view from a target is one of the true graph; the two sets
coincide. Without ECMP the executor selects, in each state, the tight next hop with the smallest
link id: the items of one batch are ordered by `(link, source label)`, the first one that holds
in a state takes it, and a link reaches a given state from at most one label of its head, so the
key is the link id alone and does not depend on the weights. A link tight in the true graph at a
node `x` on the view's selected path is tight in the view (its view weight plus the view distance
of its head is at most its true counterpart, which is `x`'s distance in both), and the view's
selected link is unfrozen and leads to a node of equal distance in both graphs, so it is tight in
the true graph too. The smallest tight link is therefore the same in both, and by induction along
the path from the target the selected paths coincide. Either way the labels of the targets, their
next hops, everything reachable from them through next hops, and their guards are those of the
unrefined run, and those guards do not depend on the updates outside `keep`. Corridor pruning and
the early exit do not change this, since both preserve exactly the labels and next hops that can
lie on a shortest path from a target (above). Labels and `settled` of other nodes can differ.

Everything the pipeline reads from the DAG of an IGP task is read from the targets: each run's
items have their source among the run's targets (a reduced waypoint instance's source is the
entry of its block, which is the run's target), reachability reads `settled[src]`, and
`waypoint_violation` and `multipath_violation` only visit labels reachable from the labels of
`src`. BGP tasks read label DAGs of other nodes (egress costs) and keep handles across runs, so
they are not refined.

**What it costs.** The rounds before the last are extra work. They are cheap where the corridor
is large and its updates matter little, and pure overhead where almost every update matters:
the rounds of a run usually take two to four times the labels of the unrefined run, and on small
inputs (Abilene, `ba:30:2`) refinement is slower overall. Measured with `examples/igp_profile`
on `double-igp ba:100:3` (62 destinations of five inputs, 30 s each, one destination at a time):
refinement finishes 57 destinations against 55, 2 to 11 rounds per run, and the 54 that both
finish take 23.6 s against 34.3 s; with 300 s the destination r41 of `--flows 20 --seed 1`
finishes in 13 s refined and not at all unrefined, r79 in 28 s against 44 s, r97 of
`--flows 5 --seed 4` in 26 s against more than 300 s. The order of the last round is the
boundary order of the view, not that of the unrefined run, and the violations, the same
functions, can have larger covers to extract under it: r97 of `--flows 20 --seed 1` takes 127 s
refined against 30 s, almost all of it in one cover, and r67 of `--flows 5 --seed 3` more than
30 s against 2 s. Allocating the kept updates in the unrefined run's boundary order instead
fixes these two and loses r41 and r97 of `--flows 5 --seed 4` (both over 300 s), so the view's
order stays. `stats.igp_rounds` counts the runs. These cover times are those of the run's
order (`CoverOrder::Same`). With the weight order of the extraction (section 8, "Variable
order of the extraction"), the default, the cover of r97 of `--flows 20 --seed 1` takes 0.8 s
instead of 129 s and the destination 14 s instead of 141 s, and r97 of `--flows 5 --seed 4`
takes 20 s instead of 34 s (one destination at a time, the view's order in both).

**Measured and not built.** With the covers fast, the rounds are most of a hard destination, and
the destinations that still fail are over the node budget in a run. Four measurements on
`double-igp ba:100:3`, one destination at a time, decided what was left alone:

- *Where the rounds spend their time.* The last two to four rounds cost as much as the final
  one or more, because every round has its own boundary order and their quality differs: r41 of
  `--flows 20 --seed 1` takes 1.2 s, 1.9 s, 2.0 s and 1.8 s with 82, 97, 99 and 100 kept updates,
  r97 takes 5.8 s with 128 and then 3.8 s with 139, r79 takes 10.5 s with 124 and then 4.3 s with
  143. The unrefined run's order in every round (above) is no remedy: r97 becomes faster (1.8 s,
  3.1 s), r79 slower (9.5 s, 9.8 s), and r41 does not finish in 200 s.
- *Predicting the later rounds from the cost bounds.* One step of the push rule on the view, with
  the kept updates at their largest weights and the frozen links at their smallest, would name
  every update the next round can add. It names almost the whole corridor: from 97 kept updates
  192 of the 194 of r41, whose fixpoint has 100, and from 128 kept updates all 270 of r97, whose
  fixpoint has 139. Bounds on distances are too coarse here; only the guards tell which link is
  used.
- *Splitting a run that is over the budget.* The four updates on top of the order were fixed to
  each of several of their 16 values, which gives smaller symbolic runs whose violations could be
  joined afterwards. For r52 of `--flows 5 --seed 6` (unsplit: over the budget after 106 s, in the
  round with 155 updates, and with `--max-nodes 100000000` over that budget too, after 159 s) the
  four cases tried run in 1.2 s to 10 s with 1.3 to 6.4 million nodes,
  but the answer is the obstacle: in one case the violation has 7.19 million nodes and 273,510
  cubes, in two the dynamic program of the waypoint exceeds the budget after 45 s and 134 s, and
  only one is small (168,812 nodes, 128,693 cubes). For r78 of `--flows 5 --seed 7` two of three
  cases tried still exceed the budget in the run, and the third ends its run with 29 million live
  nodes and does not finish its property within 200 s. A destination that remains over the
  budget is limited by the size of its violation, not by how the run is organized.
- *A search for a better boundary order.* The vertex sequence of the boundary order was improved by
  simulated annealing from the greedy sequence (swaps, moves and reversals of a segment, a fixed
  seed) on the cost `sum over steps of (edges emitted at the step) * 4^frontier`, where the frontier
  is the number of vertices with a processed and an unprocessed edge while the step's vertex is
  processed. With 200,000 moves the largest frontier of a corridor graph of 42 to 62 vertices falls
  by 0 to 3 vertices (from 14 to 11 at 47 vertices and 100 edges) and the cost by a factor between
  1.2 and 80. In the tool, with 50,000 moves per order, on the 50 generated `ba:100:3` inputs of
  `scripts/igp.sh` and 60 s each, the same 26 inputs are decided. They take 51 s in place of 82 s in
  total, and the gain is in three inputs (31.8 s to 13.6 s, 12.7 s to 5.0 s, 12.0 s to 4.2 s); the
  inputs under one second are slower, by the search itself. The other 24 stay undecided, 14 over the
  node budget and 10 over the cube limit, though sooner: they stop after 770 s in total and at most
  70 s each, against 1,277 s and at most 117 s without the search. r52 of `--flows 5 --seed 6` now
  exceeds the budget in an earlier round (134 updates, after 47 s), r78 of `--flows 5 --seed 7` in
  the round with 100 updates after 27 s. The effect on one input is erratic: with 5,000, 20,000 and
  50,000 moves four heavy inputs take 18.3 s, 14.5 s and 12.6 s (27.4 s without the search), 8.5 s,
  4.8 s and 4.7 s (12.9 s), 6.2 s, 6.4 s and 6.2 s (5.8 s), and 4.7 s, 6.9 s and 3.5 s (4.2 s). The
  frontier predicts the size of the guards only roughly, and no undecided input becomes decided, so
  the greedy sequence stays.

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

A violation of at most six variables gets its cover on truth tables (`Manager::isop_small`,
section 6), the cubes of `isop` in the task's manager, without any manager. Every other cover
is extracted in the context's cover manager, not in the task's manager:
`Ctx::emit_clauses` resets it to its initial state (`reset_to_new`), imports `viol`
(`import_with`, with the context's scratch buffers) and runs
`isop_bounded` with the cube limit and the node budget. In the run's order (always with
`CoverOrder::Same`, and for most violations with `Weight`, below) the cubes are exactly those
of `isop` in the task's manager. The extraction stops at the first cube over
the limit (the error is the cube error, as before, without computing the rest of the cover), and
with a node error when it needs more than the budget (the pipeline reports it as
`TaskTooLarge`). The garbage of the extraction, often millions of nodes for a violation of a few
hundred thousand, stays in the cover manager and is collected there, so the task's manager only
holds what the task computes, and the extraction works in a manager that holds the violation and
the live intermediate results rather than everything the task has built.

Never OR violation BDDs of different instances together.

### Variable order of the extraction

The time of `isop` depends strongly on the variable order, and the order of the run that
produced a violation is often a bad one for its cover. The recursion of Minato-Morreale walks
chains of "this variable is in no cube here" steps (the third call, on `Ld` and `U0 AND U1`),
each of which traverses the whole remaining lower bound; when variables that occur in few cubes
sit on top, these chains are long and the sets large. Measured on `double-igp ba:100:3`, the
violation of destination r97 of `--flows 20 --seed 1` (93,217 nodes, about 4,450 cubes) takes
97 to 129 s in the run's order and 0.7 s in the order below.

**The weight.** `Manager::var_weights` (section 3) gives every variable of the support a
weight, a lower bound of its influence on the function computed in one pass over the BDD. A
heavy variable is one on which the function depends often; it splits the function into
cofactors that differ much, so on top it makes the first splits of the recursion productive,
while the light variables, which occur in few cubes, end at the bottom, where the chains of
"not in a cube" steps run over small sub-functions. This is a heuristic: nothing bounds the
size of the function in the new order or the time of the extraction there.

**The decision rule** (`CoverOrder::Weight`, the default; `Ctx::set_cover_order`,
`Options::cover_order`), in `Ctx::emit_clauses`:

0. A violation of at most six variables takes the truth-table path of section 6 and none of
   the steps below.
1. A violation of fewer than `COVER_REORDER_MIN_NODES` = 1,024 nodes is extracted in the run's
   order. Their extraction takes milliseconds in any order. The size is decided by
   `node_count_capped` with the threshold as the cap, so the weights are computed only for
   violations at or above it.
2. Otherwise the weights are computed and the support ordered ascending by
   `(weight, position in the run's order)` from the bottom (`f64::total_cmp`): the heaviest
   variable on top, equal weights in their relative order. If that is the run's order, the
   violation is extracted as it is.
3. The cover manager is reset (`reset_to_new`) and the violation rebuilt there with
   `import_ordered`, bounded by `min(COVER_REORDER_FACTOR * n, hard limit)` nodes,
   `COVER_REORDER_FACTOR` = 64, `n` the nodes of the violation. If it gives up, the run's
   order is used.
4. If the rebuilt function has more than `COVER_REORDER_RATIO * n` nodes, ratio 1.5, the run's
   order is used.
5. Otherwise the cover manager is collected down to the rebuilt function and `isop_bounded`
   runs there; each cube is translated through the inverse of the rebuild's map (a
   `Vec<UpdateId>` per variable of the cover manager). The clauses are sorted as before.
6. If that extraction ends with `TooManyNodes`, the cover is extracted once more in the run's
   order before a node error is reported, so nothing that succeeds with `Same` fails for
   nodes. `TooManyCubes` is reported as it is: the limit applies to the cover extracted.

The cubes of an abandoned attempt never reach the clause database, and `stats.cubes` counts
those of the attempt reported. `stats.cover_rebuilds` counts the violations rebuilt (step 3),
`stats.cover_rebuilds_used` those extracted in the weight order (step 5).

**Where the constants come from.** Measured with a prototype on generated `double-igp
ba:100:3` inputs, one destination at a time (time of the extraction in the run's order; nodes
of the rebuilt violation, rebuild and extraction time in the weight order):

| flows/seed/destination | nodes | run's order | nodes in weight order | rebuild | extraction |
|---|---|---|---|---|---|
| 20/1/r97 | 93,217 | 97 s | 28,463 | 0.30 s | 0.62 s |
| 20/1/r41 | 184,382 | 8.0 s | 82,481 | 1.4 s | 2.3 s |
| 5/4/r97 | 412,094 | 15.7 s | 79,242 | 1.5 s | 1.2 s |
| 20/0/r92 | 115,918 | 4.1 s | 27,072 | 0.33 s | 0.14 s |
| 10/1/r18 | 45,006 | 0.97 s | 8,636 | 0.13 s | 0.04 s |
| 20/0/r94 | 30,251 | 0.09 s | 63,175 | 0.13 s | 0.65 s |
| 20/0/r97 | 23,791 | 0.12 s | 67,608 | 0.16 s | 0.68 s |
| 5/3/r21 | 18,339 | 0.38 s | 45,071 | 0.35 s | 1.36 s |

The last three are the cases where the weight order is slower; in all of them the rebuilt
violation has more than twice the nodes of the original, while wherever it is faster it has at
most 1.15 times as many. The ratio 1.5 lies between. In the weight order the extraction cost
16 to 265 microseconds per cube over all cases measured, in the run's order 18 to 20,000.

With the implementation (`examples/igp_profile`, `--cover-order same` against `weight`, the
cover time of the violation including weights and rebuild; machine load about 1):

| flows/seed/destination | nodes | same | weight (rebuild + extraction) | cubes same / weight |
|---|---|---|---|---|
| 20/1/r97 | 93,217 | 128.7 s | 0.15 + 0.66 s | 4,474 / 4,444 |
| 20/1/r41 | 184,382 | 7.7 s | 0.57 + 2.24 s | 91,661 / 91,699 |
| 20/1/r79 | 180,811 | 13.1 s | 1.12 + 6.76 s | 28,745 / 28,745 |
| 20/1/r17 | 1,473,679 | over the node limit after 112.9 s | 6.26 + 29.2 s | - / 125,517 |
| 5/4/r97 | 412,094 | 16.2 s | 0.70 + 1.02 s | 63,924 / 63,928 |
| 20/0/r92 | 115,918 | 3.7 s | 0.19 + 0.15 s | 4,009 / 4,019 |
| 10/1/r18 | 45,006 | 1.0 s | 0.06 + 0.03 s | 1,771 / 1,771 |
| 20/0/r94 | 30,251 | 0.13 s | rejected (63,175 nodes): 0.12 + 0.14 s | 4,505 |
| 20/0/r97 | 23,791 | 0.18 s | rejected (67,608 nodes): 0.08 + 0.17 s | 56,721 |
| 5/3/r21 | 18,339 | 0.52 s | rejected (45,071 nodes): 0.19 + 0.54 s | 284,884 |

**What it does not guarantee.** The cover in the weight order is an irredundant prime cover
of the same function, not the same cubes: its size differs by a few cubes either way, and the
number of rules after normalization can differ (four rule counts of `tests/fallback.rs` did,
section 13). A rejected rebuild is pure overhead, at most about the time of the rebuild
(0.1 to 0.2 s above). Nothing guarantees that an accepted rebuild makes the extraction
faster. BGP violations are far below the size threshold (at most 34 nodes in the BGP tests
and 9 in `fm2msrr ba:200:3 --primary-prefix`), so BGP covers are unchanged.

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
                     pub egress_waypoints: bool /* default false; section 9, "Egress reading" */,
                     pub fallback: bool /* default true; only synthesize reads it */,
                     pub max_conflicts: u64 /* default 1,000,000; 0 = no limit */,
                     pub fallback_search: AbSearch /* default Learn; section 5 */,
                     pub max_dead_ends: u64 /* default 1,000; learn search; 0 = no limit */,
                     pub igp_order: igp::VarOrder /* default Boundary; IGP runs with targets, section 7 */,
                     pub igp_refine: bool /* default true; runs of IGP tasks, section 7 */,
                     pub cover_order: CoverOrder /* default Weight; every cover, section 8 */,
                     pub small_covers: bool /* default true; covers on truth tables, section 6 */ }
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
    NoStringentOrder { updates: Vec<UpdateId>, clauses: Vec<Vec<Lit>>, instances: Vec<u32> },   // one cycle; fallback off
    NoSafeOrder { clauses: Vec<Vec<Lit>>, instances: Vec<u32>, minimal: bool,
                  fallback: Box<FallbackStats> },              // rules that admit no order
    SearchBudget { limit: u64, fallback: Box<FallbackStats> },  // max_conflicts spent
    RmgCycle { routers: Vec<RouterId> },
    Unsupported { what: String },                            // kept for callers; no longer produced
    ThreadPool { message: String },
}
pub fn analyze(net: &Network, opts: &Options) -> Result<Analysis, Error>;                // every instance exactly
pub fn analyze_for_synthesis(net: &Network, opts: &Options) -> Result<Analysis, Error>;  // covered instances skipped
pub fn synthesize(net: &Network, opts: &Options) -> Result<Output, Error>;
pub fn synthesize_with(net: &Network, opts: &Options,
                       on_rules: &mut dyn FnMut(&ClauseDb)) -> Result<Output, Error>;
pub struct FallbackStats { /* the counters of AbStats under the CLI's names, and the time */ }
pub struct LearnStats { /* the learn search's counters */ }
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
3. **Merge** into one `ClauseDb` in instance order; `synthesize` then runs `normalize`.
4. **Order** in two steps, as in the paper. First `synthesize_levels` on the stringent rules.
   If they are cyclic and `fallback` is on, `synthesize_ab` on the same rules with
   `max_conflicts`, `fallback_search`, `max_dead_ends` and `threads` (section 5); only then is
   `fallback_search` read. Either step's levels go through `sequence` and
   `check_sequence` (a failing check is a bug and panics). When the second step proves that
   no order exists the result is `NoSafeOrder` with the rules of the reported subset and their
   instances, in the subset's order; when the budget runs out it is `SearchBudget`. With
   `fallback` off only the first step runs, and a cycle is `NoStringentOrder` with one cycle
   of the stringent graph. Other errors of either step are excluded by the corner checks and
   panic.

`synthesize_with` hands the normalized rules to `on_rules` exactly once, after the check of the
end configurations and before ordering, so also when ordering then fails; it is not called when
an end is unsafe or the analysis fails. `synthesize` is `synthesize_with` with a hook that does
nothing; the CLI uses the hook to write the SMT-LIB file and to count the rules of a failed run.

`analyze` reports unsafe instances instead of failing, so that callers can show all of them;
`synthesize` turns a non-empty list into `Error::Unsafe`. `Error` implements `Display` given a
`Network` for names (`error.describe(&net)`). `Stats` has counters only (tasks, labels, heap
pushes, pruned pushes, BDD nodes created, peak nodes (also of the cover managers alone), cache
lookups and hits, collections during cover extraction, cubes, clauses before
and after normalization, levels, and for BGP: classes, collapsed classes, RMG nodes and edges,
nodes visited, pushes, candidates, sweeps, cost tiers, IGP runs and how many of them were run
towards property sources; `igp_rounds`, the runs of the executor made by IGP tasks, rounds of the
refinement included; `cover_rebuilds` and `cover_rebuilds_used`, the violations rebuilt in the
weight order for their cover and those whose cover was extracted there (section 8);
`small_covers`, the violations whose cover was computed on truth tables (section 6); for the lazy pipeline below: deferred and covered instances, relaxed
cubes, second-round tasks; instances read by egress; collections made to stay within the budget)
plus wall time per phase. `time_levels` is the level-based attempt (also when it finds a cycle),
`time_synth` everything after merging, the fallback included. `Stats::fallback` is `Some` iff the
fallback ran and found the order: `FallbackStats` has `rule_updates`, `passes` (`rounds`),
`components`, `component_updates`, `component_rules`, `largest_updates`, `largest_rules`,
`greedy_components` (`initial_order_valid`), `solver_components`, `solver_rounds`,
`solver_rules`, `solver_updates`, the solver's `decisions`, `propagations`, `conflicts`,
`theory_conflicts`, `restarts`, `learnt_clauses`, `deleted_clauses`, the dependency graphs
explored before the order or the proof (`graphs`, `decomposed`: 1 when the decomposition settled
a rule, `candidates`; section 5), `learn` (a `LearnStats` with `learn_components`, `dead_ends`,
`learnt_rules`, `learnt_a_updates`, `learnt_b_updates`, `proof_rules`, `handoffs`,
`learn_rounds`, `activated_rules` and `mirrored`, only under the learn search and serialized only
then), and `time` (shrinking a conflicting subset included).
It is serialized only when present, so the stats of every other run keep their keys.
`NoSafeOrder` and `SearchBudget` carry the same counters. Nothing in `Output`, `Analysis` or
`Error` other than `stats` and the `time` of `FallbackStats` may depend on timing or on the number
of threads.

### The node budget

`max_bdd_nodes` bounds what one task may hold: its live nodes are at most the budget, and no
manager of a worker ever holds more than twice the budget, in any phase.

The soft checks bound the live nodes. `igp::run` checks the budget once per label (section 7).
The pipeline checks it again after every finished instance, in every task kind, because the
dynamic programs and the conjunctions with route guards that follow a run create nodes as well.
A BGP task over the budget fails with `TaskTooLarge`: it holds route guards and label DAGs that
are still needed, so nothing can be collected. A connectivity or IGP task holds only the label
DAG of its current run at that point: it first collects garbage with that DAG as the roots and
fails only if the live nodes still take more than seven eighths of the budget. Cover extraction
runs in a separate manager with the same rule (section 8).

The hard limit bounds every phase between the checks. Each worker's two managers get the node
limit `2 * max_bdd_nodes` (saturating, `Ctx::set_node_budget`). A manager that reaches it stops
creating nodes and enters the overflow state (section 3), in which every operation returns at
once with a meaningless result; before this limit a task was measured at 57 million nodes
against a budget of 33.5 million, most of them garbage of the cover extraction. The overflow is
checked wherever a BDD result leaves the task's manager or decides something visible outside:
once per label in the IGP run and once at its end (so a label DAG, also one a BGP task caches,
is never built from overflowed guards), once per RMG node in the BGP propagation (next to the
budget check), at the start of `finish_instance` (before the corner checks, the emptiness test
and the cover), in `fit_budget` and in the BGP task's budget check (before a deferred
instance's relaxed violation is used), and in `Ctx::emit_clauses`. An overflow is reported as
`TaskTooLarge`, with the wording of the budget errors of the same task; so is a cover that needs
more nodes than the budget. A relaxed cover (section 10, "Skipping covered waypoint instances")
over the node budget counts as not covered, like one over the cube limit.

`Stats` sums the kernel counters of both managers of every worker (`bdd_nodes_created`,
`cache_lookups`, `cache_hits`); `peak_nodes` is the maximum over all managers, and
`cover_peak_nodes` that over the cover managers alone. `cover_collections` counts the
collections during cover extraction.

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
pub enum Scenario { Fm2Scrr, Scrr2Fm, Fm2Mcrr, Mcrr2Fm, Fm2Msrr, DoubleIgp, HalveIgp, Acquisition, Split,
                    Fm2McrrRehome }
pub struct Params { pub seed: u64, pub weight_max: u32, pub egresses: Option<usize>, pub clusters: Option<usize>,
                    pub flows: usize, pub shared_prefix: bool, pub primary_prefix: bool,
                    pub waypoints_only: bool, pub directed_updates: bool }
pub fn generate(scenario: Scenario, topo: &Topology, params: &Params) -> Result<Spec, GenError>;
pub struct Layout { pub reflectors: Vec<u32>, pub cluster_of: Vec<u32>, pub egresses: Vec<u32>,
                    pub primary_egress: Option<u32>, pub backup_egress: Option<u32>,
                    pub side_of: Vec<u8>, pub new_edges: Vec<u32>, pub weights: Vec<u32> }
pub fn layout(scenario: Scenario, topo: &Topology, params: &Params) -> Result<Layout, GenError>;
pub fn primary_sources(lay: &Layout) -> Vec<u32>;
```

`Scenario` has `ALL`, `name()` and `FromStr` (names as in the table below). `Params` has `Default`.
`layout` returns the decisions `generate` builds on (reflectors, clusters, egress routers, sides,
new edge routers, weights), so that tests can state what an instance looks like without parsing it
back.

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
  single-cluster scenarios. Default for the multi-cluster scenarios (`fm2mcrr`, `mcrr2fm`,
  `fm2msrr`, `fm2mcrr-rehome`): `max(2, n / 20)`. Every other
  router belongs to the cluster of its nearest reflector (BFS hops; lower reflector id on ties).
- **Full mesh** (FM): a peer session between every pair of routers.
  **Cluster layout** (RR): a peer session between every pair of reflectors, and for every other
  router one client session to its reflector (`a` = reflector, `b` = client). Nothing else.
- Update names: `rm-<a>-<b>` removes a session, `add-<a>-<b>` adds a peer session,
  `rr-<reflector>-<client>` creates or converts to a client session, `peer-<a>-<b>` converts a
  client session to a peer session, `w-<a>-<b>` changes a link weight (`w-<a>-<b>` and `w-<b>-<a>`
  with `directed_updates`), `link-<a>-<b>` adds a link, `unlink-<a>-<b>` removes one,
  `up-<new>-<old>` adds at `new` the external route of `p-<old>`, `down-<old>-<new>` removes it at
  `old`. `a`, `b` are router names in ascending router id unless the name says which comes
  first.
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
| `fm2mcrr-rehome` | FM; each egress `o` announces `p-<o>` | as `fm2mcrr`; then for each egress `o` with new edge router `e`: `up-<e>-<o>` (`add_external` of `p-<o>` at `e`, default attributes) and `down-<o>-<e>` (`remove_external` of `p-<o>` at `o`) | RR; `p-<o>` announced at `e` only |

`fm2scrr` on `n` routers therefore has `n (n - 1) / 2` updates: one per session of the full mesh.

For `acquisition` and `split`, the sides come from two seeds, the two routers of highest degree:
side A is every router at most as far (BFS hops) from the first seed as from the second, side B the
rest. Both sides are then connected by their own links. The reflector is the first seed. Both
sides get at least one egress (if `egresses` is 1, use 2).

`double-igp` and `halve-igp` have no BGP at all (no sessions, no external routes).

`fm2mcrr-rehome` is `fm2mcrr` for the same seed (the same weights, reflectors, clusters, egress
routers, sessions, session updates and properties) plus one eBGP move per egress router: the
session to the neighbouring AS that announces `p-<o>` is brought up at a new edge router `e` and
shut down at `o`, as when an edge router is retired and its circuits are re-terminated on another
router of the same PoP. The new edge router of each egress `o`, in ascending id, is the router
other than `o` that is smallest by `(tier, other cluster, hops from o)`: tier 0 is a router that
is neither a reflector nor an egress and was not chosen for an earlier egress, tier 1 one that is
neither a reflector nor an egress, tier 2 one that is not a reflector, tier 3 any router; "other
cluster" is 0 for a router of `o`'s cluster; ties are drawn from a seed stream of their own
(`STREAM_REHOME`), so nothing else of the layout changes. On the evaluation topologies (`ba:n:3`,
100 to 1,000 routers) every new edge router is of tier 0, in `o`'s cluster, and one to three hops
from `o`. An egress that is a reflector therefore hands its session to a client: the move also
takes eBGP off the reflector. `shared_prefix` and `primary_prefix` are rejected for this scenario
(the egress routers they name move).

### Properties

- BGP scenarios (all but the two IGP ones): `reachability` from every router to every prefix
  `p-..`, to `shared` and to `primary` when present. In `fm2mcrr-rehome` this includes the moved
  prefixes: every router must reach `p-<o>` before, during and after its move. For `acquisition` and `split`, only to the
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
  (README, "Limits"). Cyclic stringent rules go to the exact search on the A-B rules (sections
  5 and 10).

The paper does not pin these details down; `acquisition` and `split` in particular are this
project's reading. Every choice is a parameter.

### The Clos refresh (`clos-refresh`)

Not one of the paper's scenarios: a data-center change added to this repository, in its own
module (`clos.rs`, `generate_clos`, `ClosParams`, `ClosLayout`), outside `Scenario::ALL` because
it builds its own fabric instead of taking a `Topology`.

**Fabric**, from `clos:<pods>[:<planes>:<spines>:<tors>]` (defaults 4, 4, 4): `planes` spine
planes of `spines` spines each (`s<p>.<j>`); `pods` pods, each with `tors` ToRs (`t<q>.<i>`) and one
fabric switch per plane (`f<q>.<p>`). Every ToR is linked to every fabric switch of its pod, and
`f<q>.<p>` to every spine of plane `p`. All links have weight 1, so ECMP spreads traffic between
two ToRs over `planes * spines` shortest paths (4 hops) when they are in different pods and over
`planes` (2 hops) inside a pod.

**Refresh.** New switches replace old ones at two tiers. A new switch is in the instance from
the start without links; an old one ends without links.

- Spines: in planes `0..spine_planes` (default `planes / 2`), spines `0..spine_swaps` (default
  1; at most `spines - 1`) are replaced by `ns<p>.<j>`.
- Fabric switches: pods `0, fabric_every, 2 fabric_every, ...` (default every 4th pod; 0 for
  none) replace one fabric switch by `nf<q>.<p>`, in plane `spine_planes + k mod (planes -
  spine_planes)` for the `k`-th such pod: only planes without spine replacements, rotating.

Every port of the switches that stay is in use, so a new switch is cabled by moving the cables of
the switch it replaces, one at a time. One update per cable, removing the old link and adding the
new one on the same port of the switch that keeps it:

| Update | Moves | Count |
|---|---|---|
| `up-f<q>.<p>-ns<p>.<j>` | uplink of `f<q>.<p>` from `s<p>.<j>` to `ns<p>.<j>` | `spine_planes * spine_swaps * pods` |
| `dn-s<p>.<j>-nf<q>.<p>` | downlink of `s<p>.<j>` to pod `q` from `f<q>.<p>` to `nf<q>.<p>` | `spines` per swapped fabric switch |
| `tor-t<q>.<i>-nf<q>.<p>` | plane-`p` uplink of `t<q>.<i>` from `f<q>.<p>` to `nf<q>.<p>` | `tors` per swapped fabric switch |

Order in the file: `up-` by plane, spine, pod; then per swapped fabric switch its `dn-` (by
spine), then its `tor-` (by ToR). With `free_ports` (switches with spare ports) every move is
two updates instead, `add-<keeper>-<new>` and `rm-<keeper>-<old>`.

**Properties**: `multipath` for every pair of ToRs: at least `min_paths` paths (default `planes *
spines - ceil(spines / 2)`, 14 of 16) between pods, `planes - 1` (3 of 4) inside a pod.

What a move does to the path counts (all paths are 4-hop up-down paths, because every plane
keeps an old spine and every pod keeps its other fabric switches):

- `up-` in pod `q` for spine position `(p, j)`: racks of `q` and of a pod that has not made the
  same move share no spine at that position: one path less for every rack pair between the two
  pods. Two pods lose one path per position on which they differ.
- A fabric swap with `m` of its `spines` spine-side cables moved: a ToR still on the old switch
  has `spines - m` paths through that plane, a ToR on the new one `m`. A ToR on the new switch
  and one on the old switch of the same pod share `planes - 1` fabric switches.

Feasibility of the defaults: a swap done "half-and-half" (`ceil(spines / 2)` spine-side cables,
then every ToR, then the rest) never costs a rack pair more than `ceil(spines / 2)` paths, which
is the default slack, if no other change is under way for that pair; swaps one at a time, each
while no spine position is half moved, then the spine moves, are therefore safe. The tests check
the verdict against the exhaustive search on tiny fabrics and walk the returned orders
concretely.

The stringent rules of a fabric swap are cyclic: a rack on the old switch gives the rule "the
ToR's move before the last of any `ceil(spines / 2) + 1` spine-side moves", a rack on the new
one "some of any such set of spine-side moves before the ToR's move", and the stringent forms
put the ToR's move before and after the same spine-side moves. Every instance with a fabric swap
therefore goes to the exact search on the A-B rules (section 5).

Fabric swaps are kept out of planes with spine replacements on purpose. In such a plane the
cable between an old fabric switch and a retired spine becomes one between two new switches, and
a pod in the middle of its swap must agree with every other pod on which of the two spines it
uses. With the default slack, a hand-built variant of that layout had a safe order with two
swapped pods in the plane and none with three (the exact search proved it).

## 12. `cursor-cli`

```
cursor gen <scenario> --topology <spec> [--seed N] [--weight-max W] [--egresses K] [--clusters C]
                      [--flows F] [--shared-prefix] [--primary-prefix] [--waypoints-only]
                      [--directed-updates] [--pretty] [-o FILE]
cursor synth <FILE | -> [--threads N] [--no-ecmp] [--max-cubes N] [--max-nodes N]
                        [--no-skip-covered] [--egress-waypoints]
                        [--no-fallback] [--max-conflicts N] [--fallback-search solver|learn]
                        [--max-dead-ends N] [--igp-order first-use|boundary]
                        [--no-igp-refine] [--cover-order same|weight] [--no-small-covers]
                        [--smt2 FILE]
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

`levels[0]` is applied first, in any order inside a level. When the stringent rules are cyclic
and the fallback (section 10) found the order, `levels` are the layers of that order
(`levels_from_order`, section 5), with the same guarantee, and one more key follows `sequence`:

```json
"fallback": {"rule_updates": 13, "components": 2, "component_updates": 11, "component_rules": 23,
             "greedy_components": 2, "solver_components": 0, "solver_updates": 0,
             "solver_rules": 0, "solver_rounds": 0, "conflicts": 0}
```

These are deterministic counters only. When the fallback did not run the key is absent. Under the
learn search, the default, the key ends with one more object, `"learn": {"graphs": 3,
"decomposed": 1, "candidates": 1, "learn_components": 0, "dead_ends": 0, "learnt_rules": 0,
"learnt_a_updates": 0, "learnt_b_updates": 0, "proof_rules": 0, "handoffs": 0, "learn_rounds": 0,
"activated_rules": 0, "mirrored": 0}`: the dependency graphs explored before the order and the
learn search's counters (section 5); under `--fallback-search solver` it ends as shown.
`rule_list` only with `--rules` (the normalized A-B
rules: one of `one_of` must be applied before the last of `before_last_of`), `stats` only with
`--stats` (the engine's counters and phase times, `stats.fallback` with all of `FallbackStats`
when present, plus the tool's own phases: read, parse, lower, synthesize, write; times in
seconds). Everything except `stats` is byte-identical for any `--threads`.

`--summary` adds one tab-separated line on stderr with fifteen fields: `summary`, routers,
updates, rules, levels, exit code, synthesis time; then what the fallback did (`-`: it did not
run; `decomposition`, `greedy`, `learn` or `solver`: it found the order, and this step settled
it, `learn` when the learn search needed a dead end and no hand-over; `none`: no safe order;
`budget`), its `rule_updates`, `component_updates`, `component_rules`, `solver_updates`,
`solver_rules`, `conflicts` and its time in seconds (these seven are `-` when the eighth is).
With `--fallback-search` given explicitly, a second line with fifteen fields follows: `search`,
the search (`solver` or `learn`), `graphs`, `decomposed`, `candidates`, solver rounds, then the
learn search's dead ends, learnt rules, updates in their `one_of` and `before_last_of` sides,
proof rules, hand-overs, rounds, activated rules and mirrored components (`-` when the fallback
did not run; the last nine are `-` under the solver search). The rules are filled whenever they were derived, also when ordering then
fails. `scripts/sweep.sh` and `scripts/scale.sh` read the first seven fields into their tables.

`--no-fallback` stops after the level-based synthesis (`Options::fallback` off). `--fallback-search`
selects how the fallback goes on when the greedy order of a cyclic component is stuck
(`Options::fallback_search`): `learn`, the default (section 5, "The learn search"), or `solver`, the
CDCL solver (the paper's SMT fallback); `--max-dead-ends` is the learn search's budget per component
before the solver takes over (`Options::max_dead_ends`, default 1,000; 0 means no limit).
`--max-conflicts` is the solver's conflict budget (`Options::max_conflicts`, default 1,000,000; 0
means no limit), under `solver` or on a component that the learn search hands over. Either way the
stringent rules are tried first, and the output differs between the two searches only on inputs that
reach a search, and in the `learn` object. `--smt2 FILE` writes the normalized rules as an SMT-LIB 2
script (`write_smt2`, section 5, update names in the comments) through the hook of
`synthesize_with`: whenever the rules were derived, whatever the ordering then gives, and not when
an end configuration is unsafe. An I/O error on it is a failure with exit code 1.

`--igp-order` selects the variable order of the IGP runs (`Options::igp_order`, section 7,
"Variable order"): `boundary` (the default) or `first-use`. `boundary` applies to the runs with
targets only; a run without targets allocates on first use under either value. The rules describe the same functions
either way; their number after normalization can differ. `--no-igp-refine` turns
`Options::igp_refine` off (section 7, "Refinement of the update set"): every run of an IGP task
then has a variable for every update of its corridor. Again the functions are the same and the
covers can differ; `stats.igp_rounds` counts the runs made. `--cover-order` selects the
variable order of cover extraction (`Options::cover_order`, section 8, "Variable order of the
extraction"): `weight` (the default) or `same`, the order of the task's run. The rules describe
the same functions either way; `stats.cover_rebuilds` and `stats.cover_rebuilds_used` count the
violations rebuilt and those extracted in the weight order. `--no-small-covers` turns
`Options::small_covers` off: the cover of a violation of at most six variables is then
extracted in the cover manager too, with the same cubes (section 6); `stats.small_covers`
counts the violations whose cover was computed on truth tables.

`--max-cubes` and `--max-nodes` are the two budgets of section 10 (`max_cubes_per_property`,
`max_bdd_nodes`); a run that exceeds one says which option raises it. `--no-skip-covered` turns
`skip_covered` off, so that every waypoint instance towards a prefix is computed exactly; the
order found is safe either way, the rules reported can differ (section 10). `--egress-waypoints`
turns `egress_waypoints` on: a waypoint towards a prefix that the waypoint router announces then
means "the source selects the waypoint as egress" (section 9). An order found with it is also
safe under the default reading; an instance can be unsafe at an end (exit code 3) under this
reading only.

Failures go to stderr as readable text with names, never ids: for an unsafe end configuration the
property instances and which end (the first 20, then a count); for cyclic stringent rules with
`--no-fallback` the cycle and the property behind each step; when no safe order exists the rules
of the conflicting subset, one per line ("one of [...] before the last of [...]" and the
property; the first 20, then a count), and whether the subset is minimal ("these N rules exclude
each other") or was not shrunk to a minimal one. Exit codes: 0 success; 3 the initial or target
configuration is unsafe; 4 with `--no-fallback`, the stringent rules are cyclic, so the
level-based synthesis finds no order (a safe order may still exist); 5 no order of the updates
keeps every intermediate configuration safe; 2 a usage error (clap's default); 1 anything else
(unreadable input, invalid model, a budget exceeded, including the conflict budget, whose message
names `--max-conflicts`). Exit codes 3, 4 and 5 write nothing to standard output and create no
output file.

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
  walk along the sequence, linear in `n`). The IGP scenarios must have acyclic stringent rules
  with one flow; a five-flow variant keeps cyclic rules exercised, which the fallback then
  decides (an order, walked like the others, or `NoSafeOrder`). For instances of at most 14
  updates the fallback's verdict is compared with an exhaustive search over the
  configurations. The run gives 84 sequences, 8 instances with cyclic stringent rules, all 8
  ordered by the fallback and none without an order, and 6 verdicts compared with the
  exhaustive search. A separate test places the primary and the backup egress of
  `primary_prefix` in each position relative to the reflectors that the source rule
  distinguishes, asserting that each placement really occurs. Another asserts what the lazy
  pipeline must do there: in `fm2msrr` every deferred instance is covered and no IGP run happens
  when the two egresses are in different clusters or the primary one is a reflector, and
  otherwise some instance goes to the second round and has a clause of its own; the scenarios
  without weight changes defer nothing.
- **Random and hand-written networks** (`tests/pipeline.rs`, `bgp.rs`, `lazy.rs`,
  `egress.rs`) run with `fallback: false`: where their stringent rules are cyclic they count
  `NoStringentOrder`, and the fallback is tested on generated networks only
  (section 5 and below). The counts: 80 of 20,000 IGP networks and 17 of 6,000 BGP networks
  without a stringent order; 16 with skipping on and off in the lazy test, 42 in the egress
  test.
- **The fallback in the pipeline** (`tests/fallback.rs`, `pipeline_runs_the_fallback`), on the
  twelve Abilene inputs of section 5 and two `ba:50:2` ones: `synthesize` with the default
  options returns the levels of `synthesize_ab` on the same rules and its counters in
  `stats.fallback`, or `NoSafeOrder` with the same subset, instances and counters (9 orders,
  5 without an order); with `fallback: false` it returns `NoStringentOrder`; `synthesize_with`
  calls its hook exactly once with the normalized rules in both cases.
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
- **Variable order** (`cursor-core` unit tests of `order`, and `tests/order.rs`): the vertex
  sequence and emission order on written-out graphs (path, star, cycle, two components, a start
  without an edge, parallel edges): every edge once, the start's edges first, the tie-breaks,
  the same result on reused buffers. On generated `double-igp` and `halve-igp` inputs (Abilene,
  `ba:30:2`, `ba:50:2`): `analyze` under both orders reports the same unsafe instances and, per
  instance, the same violation, compared as BDD handles after rebuilding each instance's
  clauses as an OR of cubes in one fresh manager; `synthesize` succeeds or fails the same way and
  each order found passes `check_sequence` and the concrete walk; and the updates predicted for a
  run contain every update a first-use run meets (equal on all 54 runs of the test). A unit
  test of `igp` on a ring of six nodes with one update per link: a run without targets under
  `Boundary` allocates its variables exactly as under `FirstUse` (the prediction it skips
  differs), and a run with a target still allocates the predicted updates first, in the
  boundary order.
  `examples/igp_profile.rs` (run by hand) prints, per destination and per instance, the run's,
  the property's and the cover's time and node counts under either order.
- **Refinement of the update set** (`cursor-core` unit tests of `igp`, and `tests/refine.rs`).
  On written-out graphs (a diamond whose second path is never shortest, so its updates never get
  a variable; three paths of which each is used only once the one before is unfrozen, four
  rounds, with and without ties; a node-set run in which the cheap path leaves the set; a static
  graph, one run), with and without ECMP and with and without targets: the targets' labels,
  `settled`, the waypoint violation for every waypoint and the "two paths" violation are the
  functions of the unrefined run, and the use test on the result adds nothing; the frozen view
  itself on Fig. 3. On generated `double-igp` and `halve-igp` inputs (Abilene, `ba:30:2`,
  `ba:50:2`, 5 and 20 flows; the 20-flow inputs have several flows towards one destination),
  with and without ECMP: `analyze` with and without refinement reports the same unsafe
  instances and, per instance, the same violation (as BDD handles after rebuilding the clauses
  in one fresh manager; also on the twelve `tests/fallback.rs` inputs, with ECMP);
  `synthesize` succeeds or fails the same way and each order found passes `check_sequence` and
  the concrete walk; and for every run the pipeline plans and every run on the whole graph
  (516 runs, at most 10 rounds), the use test adds nothing to the result, the last round's
  variables are kept updates, and the kept updates all have a variable in the unrefined run.
  Six rule counts of `tests/fallback.rs` changed with refinement (other covers of the same
  functions, which the test above compares).
- **Variable order of the extraction** (`tests/cover_budget.rs`, `tests/cover_order.rs`; the
  kernel functions are in section 3). With `CoverOrder::Same`, `emit_clauses` gives cube for
  cube the clauses of the plain `isop` in the task's manager, as before. With `Weight`, on the
  same generated inputs under both orders of the run and on three larger ones (`double-igp`,
  `ba:40:2` and `ba:50:2`, 50 flows) under the default order: for every violation (153), the
  OR of the emitted clauses rebuilt in the task's manager is the violation (handle equality),
  every cube is prime (checked by a walk of the violation with the cube's literals fixed and
  one of them flipped), and every cover of at most 2,000 cubes is irredundant (no cube lies
  inside the points that at least two cubes cover); at least 25 of the violations (28 in the
  run) must have been extracted in the weight order. On eleven generated IGP inputs (Abilene to
  `ba:100:3`), `synthesize` succeeds or fails the same way under both orders, each order found
  passes `check_sequence` and the concrete walk, and at least 15 violations (20) are extracted
  in the weight order; on the four inputs of `tests/fallback.rs` whose rule counts changed,
  `analyze` gives the same unsafe instances and, per instance, the same violation under both
  orders (as BDD handles after rebuilding the clauses in one fresh manager). Four rule counts
  of `tests/fallback.rs` changed with the weight order: `double-igp ba:50:2` with 20 flows,
  seed 3, and `halve-igp ba:50:2` with 20 flows, seed 3, from 4,010 to 4,013; `double-igp
  ba:50:2` with 50 flows, seed 0, from 40,401 to 40,403, and seed 2 from 2,541 to 2,569.
  A unit test of `sym` (`emit_clauses_small_covers`) compares, under both orders of the
  extraction, the clauses of 400 functions of 1 to 9 updates with and without small covers
  (identical), checks that exactly the violations of at most six variables take the
  truth-table path, with their node count and without touching the cover manager, and that a
  cube limit one below the cover is the cube error with the same count.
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
  waypoint violated in both end configurations and exits with code 3. The fallback is run on
  generated Abilene instances (`double-igp`): 5 flows, seed 0, exits with code 4 only with
  `--no-fallback` and is otherwise ordered by the decomposition; 20 flows, seed 1, gives an
  order and the `fallback` object with fixed counters (two components, both settled by the
  greedy order), identical for 1 and 4 threads, with `stats.fallback` and its `time` under
  `--stats`; 50 flows, seed 4, exits with code 5 and names its two rules, with nothing on
  standard output and no output file; 50 flows, seed 0, needs 6 conflicts, so
  `--max-conflicts 1` is exit code 1 naming the option and `--max-conflicts 6` reports a subset
  that was not shrunk. `--smt2` writes the script for an order and for exit code 5, not for
  exit code 3, and an unwritable path is exit code 1. The fifteen `--summary` fields are
  checked without the fallback, with it, and for exit codes 3, 4, 5 and 1.
