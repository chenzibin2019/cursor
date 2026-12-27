# CURSOR

A Rust implementation of the paper "CURSOR: Configuration Update Synthesis Using Order Rules" by
Zibin Chen and Lixin Gao (IEEE INFOCOM 2023). See [Citation](#citation) for the BibTeX entry.

CURSOR takes an initial network configuration, a set of updates that lead to a target
configuration, and safety properties. It returns an order of the updates in which every
intermediate configuration satisfies the properties, or reports that no such order exists.

- [Install](#install)
- [Quick start](#quick-start)
- [Write your own instance](#write-your-own-instance)
- [Synthesize an order](#synthesize-an-order)
- [Generate instances](#generate-instances)
- [Check an order](#check-an-order)
- [What the model assumes](#what-the-model-assumes)
- [Development](#development)
- [Citation](#citation)

## Install

You need a stable Rust toolchain (CI uses 1.97.0) and a C compiler, which builds the mimalloc
allocator.

```bash
git clone https://github.com/chenzibin2019/cursor.git
cd cursor
cargo build --release
```

The binary is `target/release/cursor`. To build without a C compiler, use the system allocator:

```bash
cargo build --release --no-default-features
```

The commands below assume that `cursor` is on your `PATH`:

```bash
export PATH="$PWD/target/release:$PATH"
```

## Quick start

`examples/fig1.json` is Fig. 1 of the paper: four routers in an iBGP full mesh, where three sessions
are removed and two routers become route-reflector clients. Every router must keep a route to the
prefix that R3 announces.

```bash
cursor synth examples/fig1.json --rules
```

The output is one JSON object, reformatted here:

```json
{
  "updates": 5,
  "rules": 3,
  "levels": [
    ["rr-R1-R3", "rr-R2-R4"],
    ["rm-R1-R4", "rm-R2-R3", "rm-R3-R4"]
  ],
  "sequence": ["rr-R1-R3", "rr-R2-R4", "rm-R1-R4", "rm-R2-R3", "rm-R3-R4"],
  "rule_list": [
    {
      "one_of": ["rr-R1-R3"],
      "before_last_of": ["rm-R2-R3"],
      "property": "reachability R2 -> prefix d"
    },
    {
      "one_of": ["rr-R2-R4"],
      "before_last_of": ["rm-R1-R4", "rm-R3-R4"],
      "property": "reachability R4 -> prefix d"
    },
    {
      "one_of": ["rr-R1-R3", "rr-R2-R4"],
      "before_last_of": ["rm-R3-R4"],
      "property": "reachability R4 -> prefix d"
    }
  ]
}
```

| Field       | Meaning                                                                                                                                                |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `levels`    | The updates in groups. Apply level 0 first, then level 1, and so on. Inside a level, any order is safe.                                                |
| `sequence`  | The levels concatenated: one safe order.                                                                                                               |
| `rule_list` | Only with `--rules`. Each rule says that one of `one_of` must be applied before the last of `before_last_of`, and names the property that requires it. |

The other examples:

| File                     | Shows                                                                                                         |
| ------------------------ | ------------------------------------------------------------------------------------------------------------- |
| `examples/triangle.json` | IGP weight changes under a waypoint property                                                                  |
| `examples/ebgp.json`     | leaves of an eBGP fabric moved from an old spine to a new one                                                 |
| `examples/fig3.json`     | Fig. 3 of the paper; its initial and target configurations violate the property, so `synth` exits with code 3 |

## Write your own instance

An instance is one JSON object:

```json
{
  "routers": ["R1", "R2", "R3"],
  "links": [
    { "a": "R3", "b": "R2", "weight": 4 },
    { "a": "R2", "b": "R1", "weight": 4 },
    { "a": "R3", "b": "R1", "weight": 9 }
  ],
  "updates": [
    {
      "id": "a",
      "deltas": [{ "set_weight": { "a": "R3", "b": "R2", "weight": 8 } }]
    },
    {
      "id": "b",
      "deltas": [{ "set_weight": { "a": "R2", "b": "R1", "weight": 8 } }]
    },
    {
      "id": "c",
      "deltas": [{ "set_weight": { "a": "R3", "b": "R1", "weight": 18 } }]
    }
  ],
  "properties": [{ "waypoint": { "src": "R3", "dst": "R1", "via": "R2" } }]
}
```

### Initial configuration

`routers` and `links` are required; everything else may be left out. Unknown fields are rejected.

| Field      | Entries                                                                                                                                                 |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `routers`  | Router names.                                                                                                                                           |
| `links`    | IGP links, `{a, b, weight}`. Use `weight_ab` and `weight_ba` instead of `weight` for one weight per direction. Write `[]` for a network without an IGP. |
| `ibgp`     | iBGP sessions, `{a, b, kind}`. `kind` is `"peer"`, or `"client"` when `b` is a route-reflector client of `a`.                                           |
| `external` | Routes that enter the network at a router, `{router, prefix}`, with optional `local_pref` (default 100), `as_path_len`, `origin` and `med` (default 0). |
| `asns`     | AS numbers, `{router, asn}`. Every router with an eBGP session needs one.                                                                               |
| `ebgp`     | eBGP sessions between two routers of the instance, `{a, b}`. Each has a cable of its own, which is not listed in `links`.                               |

### Updates

An update has a unique `id` and a list of `deltas` that take effect together. Each delta is an
object with one key:

| Changes         | Deltas                                                                                                                          |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| Links           | `set_weight {a, b, weight}` (add `"directed": true` to change only `a` to `b`), `add_link {a, b, weight}`, `remove_link {a, b}` |
| iBGP sessions   | `add_session {a, b, kind}`, `remove_session {a, b}`, `set_session {a, b, kind}`                                                 |
| eBGP sessions   | `add_ebgp {a, b}`, `remove_ebgp {a, b}`                                                                                         |
| External routes | `add_external {router, prefix, ...}`, `remove_external {router, prefix}`, `set_external {router, prefix, ...}`                  |

At most one update may touch any given link, session or route. If several changes to one element
belong together, combine them into a single delta.

### Properties

| Property                          | Holds when                                                   |
| --------------------------------- | ------------------------------------------------------------ |
| `reachability {src, dst}`         | `src` can reach `dst`                                        |
| `waypoint {src, dst, via}`        | every forwarding path from `src` to `dst` goes through `via` |
| `multipath {src, dst, min_paths}` | `src` has at least `min_paths` shortest paths to `dst`       |

For a destination outside the network, give `prefix` instead of `dst`. `src`, `dst` and `prefix`
accept `"*"` for all routers or all prefixes:

```json
{ "reachability": { "src": "*", "prefix": "*" } }
```

[docs/design.md](docs/design.md), section 4, has the complete format and the validation rules.

## Synthesize an order

```bash
cursor synth instance.json -o order.json
```

Use `-` as the file name to read the instance from standard input.

CURSOR first orders the updates level by level using the stringent form of the rules. If those rules
are cyclic, it searches exactly on the A-B rules, which either finds an order or proves that none
exists.

### Exit codes

| Code | Meaning                                                                | What to do                                                      |
| ---- | ---------------------------------------------------------------------- | --------------------------------------------------------------- |
| 0    | An order was found.                                                    |                                                                 |
| 1    | Unreadable input, an invalid model, or a budget exceeded.              | Read the message. For a budget, raise the option that it names. |
| 2    | The command line is malformed.                                         | See `cursor synth --help`.                                      |
| 3    | The initial or the target configuration already violates a property.   | Fix the configuration or the property named in the message.     |
| 4    | Only with `--no-fallback`: the stringent rules are cyclic.             | Run again without `--no-fallback`.                              |
| 5    | No safe order exists. The message lists rules that exclude each other. | Relax a property, or split or change the updates.               |

### Common options

| Option                            | Effect                                                                                                                   |
| --------------------------------- | ------------------------------------------------------------------------------------------------------------------------ |
| `-o FILE`                         | Write the result to a file instead of standard output.                                                                   |
| `--rules`                         | Add the order rules, with the property behind each.                                                                      |
| `--stats`                         | Add counters and phase times.                                                                                            |
| `--summary`                       | Print a one-line, tab-separated summary to standard error.                                                               |
| `--smt2 FILE`                     | Write the A-B rules as an SMT-LIB 2 script, satisfiable if and only if a safe order exists.                              |
| `--threads N`                     | Number of worker threads. The default, 0, uses one per core. The order does not depend on it.                            |
| `--no-ecmp`                       | Use one next hop per router instead of equal-cost multi-path forwarding.                                                 |
| `--egress-waypoints`              | For a waypoint that announces the prefix itself, require that the source selects it as egress.                           |
| `--no-fallback`                   | Run only the level-based synthesis.                                                                                      |
| `--fallback-search learn\|solver` | Choose the exact search: `learn` (default) learns order rules at dead ends, `solver` uses the built-in SAT-based solver. |

### Budgets

A run that would grow too large stops with exit code 1 and names the budget it hit:

| Option            | Limits                                               | Default  |
| ----------------- | ---------------------------------------------------- | -------- |
| `--max-nodes`     | live BDD nodes per task; raising it uses more memory | 33554432 |
| `--max-cubes`     | cubes in the violation of one property               | 100000   |
| `--max-conflicts` | conflicts in the SAT-based solver; 0 for no limit    | 1000000  |

`cursor synth --help` lists every option, including those that tune the BDD variable order.

## Generate instances

`cursor gen` writes instances for a scenario on a topology:

```bash
cursor gen fm2msrr --topology ba:100:3 -o instance.json
cursor synth instance.json --summary -o order.json
```

The same options and `--seed` always produce the same instance.

### Scenarios

| Name                      | Change                                                                                            |
| ------------------------- | ------------------------------------------------------------------------------------------------- |
| `fm2scrr`, `scrr2fm`      | full iBGP mesh to one route-reflector cluster, and back                                           |
| `fm2mcrr`, `mcrr2fm`      | full iBGP mesh to several clusters, and back                                                      |
| `fm2msrr`                 | as `fm2mcrr`, with the weight of every cross-cluster link doubled                                 |
| `double-igp`, `halve-igp` | every IGP weight doubled or halved, under waypoint properties                                     |
| `acquisition`, `split`    | two networks merged into one cluster, and back                                                    |
| `fm2mcrr-rehome`          | as `fm2mcrr`, with the eBGP session of every egress router moved to another router of its cluster |
| `clos-refresh`            | spines and fabric switches of an eBGP Clos fabric replaced, one cable move per update             |

The last two are additions of this repository; the others are the scenarios of the paper.

### Topologies

| `--topology`                             | Network                                                                       |
| ---------------------------------------- | ----------------------------------------------------------------------------- |
| `abilene`                                | the Abilene backbone                                                          |
| `ring:<n>`                               | a ring of `n` routers                                                         |
| `grid:<w>x<h>`                           | a `w` by `h` grid                                                             |
| `ba:<n>:<m>`                             | a Barabasi-Albert graph with `n` routers, each new one attached to `m` others |
| `gml:<path>`                             | a Topology Zoo GML file                                                       |
| `clos:<pods>[:<planes>:<spines>:<tors>]` | a Clos fabric, only for `clos-refresh`                                        |

Topology Zoo files are not bundled. This script downloads them to `eval/data/zoo` (it needs Git and
Python 3):

```bash
eval/fetch-zoo.sh
cursor gen fm2mcrr --topology gml:eval/data/zoo/Geant2012.gml -o geant.json
```

### Common options

| Option           | Effect                                                                       |
| ---------------- | ---------------------------------------------------------------------------- |
| `--seed N`       | Seed of every random choice.                                                 |
| `--weight-max W` | Draw the initial link weights from 1 to `W`.                                 |
| `--egresses K`   | Number of egress routers that announce prefixes.                             |
| `--clusters C`   | Number of route reflectors, for the scenarios with several clusters.         |
| `--flows F`      | Number of waypoint properties, for `double-igp` and `halve-igp`.             |
| `--min-paths K`  | Equal-cost paths that racks in different pods must keep, for `clos-refresh`. |
| `--pretty`       | Indent the JSON.                                                             |

`cursor gen --help` lists the rest, and [docs/design.md](docs/design.md), section 11, defines every
scenario.

## Check an order

The `walk` example checks an order independently of the synthesis. It generates an instance,
synthesizes an order, builds every configuration along that order concretely and checks every
property in each one:

```bash
cargo run -p cursor-testkit --release --example walk -- fm2msrr ba:50:2
```

To check an order of your own for a generated instance, pass a file with the update names separated
by white space, or the output of `cursor synth`:

```bash
cargo run -p cursor-testkit --release --example walk -- fm2msrr ba:50:2 --order my-order.txt
```

It exits with code 0 when no configuration violates a property.

## What the model assumes

- **Updates.** Each update is atomic, and the network converges before the next one is applied.
  Transient states during convergence are not covered.
- **IGP.** Link weights are integers from 1 to 16777215, and forwarding follows all equal-cost
  shortest paths unless `--no-ecmp` is given.
- **iBGP.** Routes follow the BiNode abstraction of the paper: a router always prefers a route
  learned over eBGP or from a client, then compares local preference, AS-path length, origin, MED,
  eBGP over iBGP, and the IGP cost to the egress. MED is compared across all neighbours.
- **eBGP inside the instance.** This is meant for fabrics that route with eBGP only. Routes are
  ranked by AS-path length alone. An instance that has both iBGP and eBGP sessions and asks for
  prefixes is rejected; to model eBGP sessions with outside networks, use `external` routes.
- **Input.** Only the JSON format above is read. There is no parser for vendor configurations.

## Development

```bash
./ci.sh
```

runs the formatting check, the lints and the test suite, as CI does.

| Path                      | Contents                                                                      |
| ------------------------- | ----------------------------------------------------------------------------- |
| `crates/cursor-cli`       | the `cursor` binary                                                           |
| `crates/cursor-core`      | symbolic execution of the IGP, BGP and forwarding, and the synthesis pipeline |
| `crates/cursor-rules`     | order rules, level-based synthesis, exact search, SMT-LIB export              |
| `crates/cursor-bdd`       | the BDD engine                                                                |
| `crates/cursor-model`     | the JSON format, validation and the internal model                            |
| `crates/cursor-scenarios` | topologies and scenario generators                                            |
| `crates/cursor-testkit`   | reference implementations and brute-force checks, for the tests and `walk`    |
| `examples/`               | small instances                                                               |
| `scripts/`, `eval/`       | evaluation scripts                                                            |
| `docs/design.md`          | algorithms and implementation notes                                           |

## Citation

If you use this software, please cite the paper:

```bibtex
@INPROCEEDINGS{10228930,
  author={Chen, Zibin and Gao, Lixin},
  booktitle={IEEE INFOCOM 2023 - IEEE Conference on Computer Communications},
  title={CURSOR: Configuration Update Synthesis Using Order Rules},
  year={2023},
  volume={},
  number={},
  pages={1-10},
  doi={10.1109/INFOCOM53939.2023.10228930}}
```
