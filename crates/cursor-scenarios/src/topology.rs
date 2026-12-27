//! Topologies (design.md, section 11, "Topologies").

use std::collections::{BTreeMap, BTreeSet};

use crate::error::GenError;
use crate::graph::Adjacency;
use crate::rng::Rng;

/// An undirected physical topology.
///
/// Invariants, checked by [`Topology::validate`] and relied on by every generator: at least three
/// routers; names unique, non-empty, not the property wildcard `*` and without `-` (the separator
/// inside update names such as `rm-<a>-<b>`); edges `(a, b)` with
/// `a < b < names.len()`, strictly ascending (hence no parallel edges and no self-loops); the
/// graph is connected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Topology {
    /// Router names; the position is the router id.
    pub names: Vec<String>,
    /// Undirected edges as `(a, b)` with `a < b`, sorted.
    pub edges: Vec<(u32, u32)>,
}

impl Topology {
    /// Number of routers.
    pub fn num_routers(&self) -> usize {
        self.names.len()
    }

    /// Degree of every router.
    pub fn degrees(&self) -> Vec<usize> {
        let mut d = vec![0; self.names.len()];
        for &(a, b) in &self.edges {
            d[a as usize] += 1;
            d[b as usize] += 1;
        }
        d
    }

    /// Checks the invariants listed on [`Topology`].
    pub fn validate(&self) -> Result<(), GenError> {
        let bad = |m: String| Err(GenError::InvalidTopology(m));
        let n = self.names.len();
        if n < 3 {
            return bad(format!("{n} routers, at least 3 are needed"));
        }
        if n > u32::MAX as usize {
            return bad(format!("{n} routers do not fit router ids of 32 bits"));
        }
        let mut seen = BTreeSet::new();
        for name in &self.names {
            // `-` separates router names inside update names (`rm-<a>-<b>`); allowing it in a
            // router name could make two different updates share a name.
            if name.is_empty() || name == cursor_model::spec::WILDCARD || name.contains('-') {
                return bad(format!(
                    "router name {name:?} is not allowed (empty, \"*\" or containing '-')"
                ));
            }
            if !seen.insert(name.as_str()) {
                return bad(format!("duplicate router name {name:?}"));
            }
        }
        for (i, &(a, b)) in self.edges.iter().enumerate() {
            if a >= b || b as usize >= n {
                return bad(format!(
                    "edge {i} = ({a}, {b}) must satisfy a < b < {n} (the number of routers)"
                ));
            }
            if i > 0 && self.edges[i - 1] >= (a, b) {
                return bad(format!(
                    "edge {i} = ({a}, {b}) is not strictly after edge {} = {:?}",
                    i - 1,
                    self.edges[i - 1]
                ));
            }
        }
        let dist = Adjacency::new(n, &self.edges).bfs(0);
        if let Some(r) = dist.iter().position(|d| d.is_none()) {
            return bad(format!(
                "not connected: no path from {} to {}",
                self.names[0], self.names[r]
            ));
        }
        Ok(())
    }

    fn generated(n: usize, mut edges: Vec<(u32, u32)>) -> Topology {
        edges.sort_unstable();
        edges.dedup();
        Topology {
            names: (0..n).map(|i| format!("r{i}")).collect(),
            edges,
        }
    }
}

/// Builds a topology from a spec (design.md, section 11, "Topologies"):
///
/// - `ba:<n>:<m>`: Barabasi-Albert with `n >= 3` routers and `1 <= m < n`; the only spec that
///   uses `seed`;
/// - `ring:<n>` with `n >= 3`;
/// - `grid:<w>x<h>` with `w, h >= 1` and `w * h >= 3`; router `y * w + x` is at column `x`, row `y`;
/// - `abilene`: the 11-router, 14-link Abilene backbone, routers named after their cities;
/// - `gml:<path>`: a Topology Zoo GML file, see [`parse_gml`].
pub fn topology(spec: &str, seed: u64) -> Result<Topology, GenError> {
    let bad = |reason: String| GenError::TopologySpec {
        spec: spec.to_string(),
        reason,
    };
    let num = |s: &str, what: &str| -> Result<usize, GenError> {
        s.parse::<u32>()
            .map(|v| v as usize)
            .map_err(|_| bad(format!("{what} {s:?} is not a non-negative 32-bit integer")))
    };
    let topo = if let Some(path) = spec.strip_prefix("gml:") {
        let text = std::fs::read_to_string(path).map_err(|e| GenError::Gml {
            path: path.to_string(),
            reason: e.to_string(),
        })?;
        parse_gml(&text).map_err(|reason| GenError::Gml {
            path: path.to_string(),
            reason,
        })?
    } else if spec == "abilene" {
        abilene()
    } else if let Some(rest) = spec.strip_prefix("ba:") {
        let (n, m) = rest
            .split_once(':')
            .ok_or_else(|| bad("expected ba:<n>:<m>".to_string()))?;
        let (n, m) = (num(n, "n")?, num(m, "m")?);
        if n < 3 {
            return Err(bad(format!("n = {n}, at least 3 routers are needed")));
        }
        if m < 1 || m >= n {
            return Err(bad(format!("m = {m} must satisfy 1 <= m < n = {n}")));
        }
        barabasi_albert(n, m, seed)
    } else if let Some(n) = spec.strip_prefix("ring:") {
        let n = num(n, "n")?;
        if n < 3 {
            return Err(bad(format!("n = {n}, a ring needs at least 3 routers")));
        }
        let mut edges: Vec<(u32, u32)> = (0..n as u32 - 1).map(|i| (i, i + 1)).collect();
        edges.push((0, n as u32 - 1));
        Topology::generated(n, edges)
    } else if let Some(rest) = spec.strip_prefix("grid:") {
        let (w, h) = rest
            .split_once('x')
            .ok_or_else(|| bad("expected grid:<w>x<h>".to_string()))?;
        let (w, h) = (num(w, "w")?, num(h, "h")?);
        let n = w
            .checked_mul(h)
            .filter(|&n| n <= u32::MAX as usize)
            .ok_or_else(|| bad(format!("{w} x {h} routers do not fit 32-bit router ids")))?;
        if w < 1 || h < 1 || n < 3 {
            return Err(bad(format!(
                "{w} x {h}: both sides must be at least 1 and the grid must have at least 3 routers"
            )));
        }
        let mut edges = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let id = (y * w + x) as u32;
                if x + 1 < w {
                    edges.push((id, id + 1));
                }
                if y + 1 < h {
                    edges.push((id, id + w as u32));
                }
            }
        }
        Topology::generated(n, edges)
    } else {
        return Err(bad(
            "expected ba:<n>:<m>, ring:<n>, grid:<w>x<h>, abilene or gml:<path>".to_string(),
        ));
    };
    topo.validate()?;
    Ok(topo)
}

/// Clique on `m + 1` routers, then router `v` attaches to `m` distinct earlier routers drawn with
/// probability proportional to degree. Drawing uniformly from the list of edge endpoints gives
/// exactly that distribution; a repeated draw is rejected so the `m` targets are distinct.
fn barabasi_albert(n: usize, m: usize, seed: u64) -> Topology {
    let mut edges = Vec::with_capacity(m * (m + 1) / 2 + (n - m - 1) * m);
    let mut endpoints: Vec<u32> = Vec::with_capacity(2 * edges.capacity());
    for a in 0..=m as u32 {
        for b in a + 1..=m as u32 {
            edges.push((a, b));
            endpoints.extend([a, b]);
        }
    }
    let mut rng = Rng::new(seed);
    let mut chosen = Vec::with_capacity(m);
    for v in m as u32 + 1..n as u32 {
        chosen.clear();
        while chosen.len() < m {
            let t = endpoints[rng.below(endpoints.len() as u64) as usize];
            if !chosen.contains(&t) {
                chosen.push(t);
            }
        }
        // Endpoints are appended only after all m targets are drawn, so that `v`'s own new edges
        // do not change the distribution of its later targets.
        for &t in &chosen {
            edges.push((t, v));
            endpoints.extend([t, v]);
        }
    }
    Topology::generated(n, edges)
}

fn abilene() -> Topology {
    const NAMES: [&str; 11] = [
        "Seattle",
        "Sunnyvale",
        "LosAngeles",
        "Denver",
        "KansasCity",
        "Houston",
        "Chicago",
        "Indianapolis",
        "Atlanta",
        "WashingtonDC",
        "NewYork",
    ];
    const EDGES: [(u32, u32); 14] = [
        (0, 1),  // Seattle - Sunnyvale
        (0, 3),  // Seattle - Denver
        (1, 2),  // Sunnyvale - Los Angeles
        (1, 3),  // Sunnyvale - Denver
        (2, 5),  // Los Angeles - Houston
        (3, 4),  // Denver - Kansas City
        (4, 5),  // Kansas City - Houston
        (4, 7),  // Kansas City - Indianapolis
        (5, 8),  // Houston - Atlanta
        (6, 7),  // Chicago - Indianapolis
        (6, 10), // Chicago - New York
        (7, 8),  // Indianapolis - Atlanta
        (8, 9),  // Atlanta - Washington DC
        (9, 10), // Washington DC - New York
    ];
    Topology {
        names: NAMES.iter().map(|s| s.to_string()).collect(),
        edges: EDGES.to_vec(),
    }
}

// ---------------------------------------------------------------------------------------------
// GML

#[derive(Debug)]
enum Tok<'a> {
    Open,
    Close,
    Str(&'a str),
    Word(&'a str),
}

/// Splits GML text into brackets, quoted strings and bare words. Line structure is irrelevant:
/// Topology Zoo files put several keys on one line as often as one per line. `#` starts a
/// comment when it begins a token.
fn tokenize(text: &str) -> Result<Vec<(Tok<'_>, usize)>, String> {
    let bytes = text.as_bytes();
    let mut toks = Vec::new();
    let mut i = 0;
    let mut line = 1;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'\n' => {
                line += 1;
                i += 1;
            }
            _ if c.is_ascii_whitespace() => i += 1,
            b'#' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'[' => {
                toks.push((Tok::Open, line));
                i += 1;
            }
            b']' => {
                toks.push((Tok::Close, line));
                i += 1;
            }
            b'"' => {
                let start = i + 1;
                let end = text[start..]
                    .find('"')
                    .map(|k| start + k)
                    .ok_or_else(|| format!("line {line}: unterminated string"))?;
                toks.push((Tok::Str(&text[start..end]), line));
                line += text[start..end].matches('\n').count();
                i = end + 1;
            }
            _ => {
                let start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && !matches!(bytes[i], b'[' | b']' | b'"')
                {
                    i += 1;
                }
                toks.push((Tok::Word(&text[start..i]), line));
            }
        }
    }
    Ok(toks)
}

#[derive(Debug)]
enum Value<'a> {
    List(Vec<(&'a str, Value<'a>)>),
    Str(&'a str),
    Word(&'a str),
}

fn parse_list<'a>(
    toks: &[(Tok<'a>, usize)],
    pos: &mut usize,
    nested: bool,
) -> Result<Vec<(&'a str, Value<'a>)>, String> {
    let mut out = Vec::new();
    loop {
        let Some((tok, line)) = toks.get(*pos) else {
            return if nested {
                Err("unexpected end of file: a '[' is not closed".to_string())
            } else {
                Ok(out)
            };
        };
        *pos += 1;
        let key = match tok {
            Tok::Close if nested => return Ok(out),
            Tok::Close => return Err(format!("line {line}: ']' without a matching '['")),
            Tok::Word(w) => *w,
            Tok::Open => return Err(format!("line {line}: expected a key, found '['")),
            Tok::Str(s) => return Err(format!("line {line}: expected a key, found \"{s}\"")),
        };
        let Some((tok, line)) = toks.get(*pos) else {
            return Err(format!("line {line}: key {key:?} has no value"));
        };
        *pos += 1;
        let value = match tok {
            Tok::Open => Value::List(parse_list(toks, pos, true)?),
            Tok::Str(s) => Value::Str(s),
            Tok::Word(w) => Value::Word(w),
            Tok::Close => return Err(format!("line {line}: key {key:?} has no value")),
        };
        out.push((key, value));
    }
}

fn int_field(entries: &[(&str, Value<'_>)], key: &str) -> Option<i64> {
    entries.iter().find_map(|(k, v)| match v {
        Value::Word(w) | Value::Str(w) if *k == key => w.trim().parse::<i64>().ok(),
        _ => None,
    })
}

/// Parses Topology Zoo GML text.
///
/// Reads the first `graph [ .. ]` block; inside it only `node [ id .. label ".." ]` and
/// `edge [ source .. target .. ]` matter, every other key (nested blocks included) is skipped.
/// Self-loops and parallel edges are dropped and only the largest connected component is kept,
/// the one with the smallest node id on ties. Routers are numbered in ascending GML node id.
///
/// Naming: a node's label is trimmed and each whitespace character and each `-` replaced by `_`
/// (`-` separates router names inside update names, see [`Topology`]); the result
/// is the router name if it is non-empty, unique among the kept nodes, not `*` (the property
/// wildcard) and not of the form `n<digits>` (which could clash with a fallback name). Every
/// other node is named `n<id>` (`n_<|id|>` for a negative id, to keep `-` out of names).
///
/// Errors (structural damage, not unusual content): unbalanced brackets, an unterminated string,
/// no `graph` block, a node without an integer `id`, two nodes with the same `id`, an edge without
/// integer `source` and `target` or with an endpoint that is not a node, and a largest component
/// of fewer than three routers.
pub fn parse_gml(text: &str) -> Result<Topology, String> {
    let toks = tokenize(text)?;
    let mut pos = 0;
    let top = parse_list(&toks, &mut pos, false)?;
    let graph = top
        .iter()
        .find_map(|(k, v)| match v {
            Value::List(l) if *k == "graph" => Some(l),
            _ => None,
        })
        .ok_or_else(|| "no graph [ .. ] block".to_string())?;

    // GML id -> label (None when absent).
    let mut nodes: BTreeMap<i64, Option<String>> = BTreeMap::new();
    let mut raw_edges = Vec::new();
    for (k, v) in graph {
        let Value::List(entries) = v else { continue };
        match *k {
            "node" => {
                let id = int_field(entries, "id")
                    .ok_or_else(|| format!("node #{} has no integer id", nodes.len()))?;
                let label = entries.iter().find_map(|(k, v)| match v {
                    Value::Str(s) | Value::Word(s) if *k == "label" => Some(s.to_string()),
                    _ => None,
                });
                if nodes.insert(id, label).is_some() {
                    return Err(format!("two nodes with id {id}"));
                }
            }
            "edge" => {
                let (Some(s), Some(t)) =
                    (int_field(entries, "source"), int_field(entries, "target"))
                else {
                    return Err(format!(
                        "edge #{} lacks an integer source or target",
                        raw_edges.len()
                    ));
                };
                raw_edges.push((s, t));
            }
            _ => {}
        }
    }
    let ids: Vec<i64> = nodes.keys().copied().collect();
    let index = |id: i64| ids.binary_search(&id).ok();
    let mut edges = BTreeSet::new();
    for &(s, t) in &raw_edges {
        let (Some(a), Some(b)) = (index(s), index(t)) else {
            return Err(format!("edge {s} -> {t} names a node that does not exist"));
        };
        if a != b {
            edges.insert((a.min(b) as u32, a.max(b) as u32));
        }
    }
    let edges: Vec<(u32, u32)> = edges.into_iter().collect();

    // Largest component; scanning in ascending id and replacing only on a strictly larger size
    // keeps the component with the smallest id on ties.
    let adj = Adjacency::new(ids.len(), &edges);
    let mut comp = vec![usize::MAX; ids.len()];
    let mut best: Option<(usize, usize)> = None; // (component, size)
    for start in 0..ids.len() {
        if comp[start] != usize::MAX {
            continue;
        }
        let members: Vec<usize> = adj
            .bfs(start as u32)
            .iter()
            .enumerate()
            .filter(|(_, d)| d.is_some())
            .map(|(i, _)| i)
            .collect();
        for &m in &members {
            comp[m] = start;
        }
        if best.is_none_or(|(_, size)| members.len() > size) {
            best = Some((start, members.len()));
        }
    }
    let Some((keep, size)) = best else {
        return Err("the graph has no nodes".to_string());
    };
    if size < 3 {
        return Err(format!(
            "the largest connected component has {size} node(s), at least 3 are needed"
        ));
    }
    let kept: Vec<usize> = (0..ids.len()).filter(|&i| comp[i] == keep).collect();
    let mut new_id = vec![u32::MAX; ids.len()];
    for (k, &old) in kept.iter().enumerate() {
        new_id[old] = k as u32;
    }
    let edges: Vec<(u32, u32)> = edges
        .iter()
        .filter(|&&(a, _)| comp[a as usize] == keep)
        .map(|&(a, b)| (new_id[a as usize], new_id[b as usize]))
        .collect();

    let clean = |old: usize| -> Option<String> {
        let label = nodes[&ids[old]].as_deref()?.trim();
        let name: String = label
            .chars()
            .map(|c| {
                if c.is_whitespace() || c == '-' {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        let numeric_fallback = name.len() > 1
            && name.starts_with('n')
            && name[1..].bytes().all(|b| b.is_ascii_digit() || b == b'_');
        (!name.is_empty() && name != cursor_model::spec::WILDCARD && !numeric_fallback)
            .then_some(name)
    };
    let labels: Vec<Option<String>> = kept.iter().map(|&o| clean(o)).collect();
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    for l in labels.iter().flatten() {
        *count.entry(l).or_default() += 1;
    }
    let names = kept
        .iter()
        .zip(&labels)
        .map(|(&old, l)| match l {
            Some(l) if count[l.as_str()] == 1 => l.clone(),
            _ => fallback_name(ids[old]),
        })
        .collect();
    let mut edges = edges;
    edges.sort_unstable();
    Ok(Topology { names, edges })
}

fn fallback_name(id: i64) -> String {
    if id < 0 {
        format!("n_{}", id.unsigned_abs())
    } else {
        format!("n{id}")
    }
}
