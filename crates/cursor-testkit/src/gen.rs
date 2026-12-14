//! Random small instances for the cross-checks.
//!
//! Networks are connected, with small weights (1 to 10 by default) so that equal-cost paths are
//! common. Updates are drawn from `set_weight` (both directions or one), `add_link` and
//! `remove_link`, and every directed link is touched by at most one update, as the model
//! requires. Updates sometimes bundle two deltas.

use std::collections::BTreeSet;

use cursor_model::spec::{Delta, Dst, LinkSpec, PropertySpec, UpdateSpec};
use cursor_model::{Network, Spec};

use crate::rng::Rng;

/// Shape of the random instances.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct GenConfig {
    /// Fewest routers.
    pub min_routers: usize,
    /// Most routers.
    pub max_routers: usize,
    /// Largest initial or new weight.
    pub max_weight: u32,
    /// Most updates.
    pub max_updates: usize,
    /// Most property specs (each one instance, no wildcards).
    pub max_properties: usize,
    /// Allow `add_link` and `remove_link`.
    pub existence_changes: bool,
    /// Allow directed `set_weight` and asymmetric initial weights.
    pub directed: bool,
}

impl Default for GenConfig {
    fn default() -> Self {
        GenConfig {
            min_routers: 3,
            max_routers: 8,
            max_weight: 10,
            max_updates: 10,
            max_properties: 6,
            existence_changes: true,
            directed: true,
        }
    }
}

fn name(i: usize) -> String {
    format!("R{i}")
}

/// A random spec.
pub fn random_spec(rng: &mut Rng, cfg: &GenConfig) -> Spec {
    let n = rng.range(cfg.min_routers as u64, cfg.max_routers as u64) as usize;
    let mut spec = Spec::new((0..n).map(name));
    let w = |rng: &mut Rng| rng.range(1, u64::from(cfg.max_weight)) as u32;

    // A random spanning tree plus a few chords.
    let mut linked: BTreeSet<(usize, usize)> = BTreeSet::new();
    for i in 1..n {
        let j = rng.index(i);
        linked.insert((j, i));
    }
    let extra = rng.index(n + 1);
    for _ in 0..extra {
        let a = rng.index(n);
        let b = rng.index(n);
        if a != b {
            linked.insert((a.min(b), a.max(b)));
        }
    }
    let initial: Vec<(usize, usize)> = linked.iter().copied().collect();
    for &(a, b) in &initial {
        if cfg.directed && rng.chance(1, 5) {
            spec.links
                .push(LinkSpec::asymmetric(name(a), name(b), w(rng), w(rng)));
        } else {
            spec.links.push(LinkSpec::new(name(a), name(b), w(rng)));
        }
    }

    // Directed links touched so far, and pairs added by updates.
    let mut touched: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut added: BTreeSet<(usize, usize)> = BTreeSet::new();
    let num_updates = rng.index(cfg.max_updates + 1);
    for u in 0..num_updates {
        let ndeltas = if rng.chance(1, 5) { 2 } else { 1 };
        let mut deltas = Vec::new();
        for _ in 0..ndeltas {
            for _attempt in 0..20 {
                let kind = rng.index(4);
                let free = |p: &(usize, usize), touched: &BTreeSet<(usize, usize)>| {
                    !touched.contains(p) && !touched.contains(&(p.1, p.0))
                };
                match kind {
                    0 | 1 if kind == 0 || cfg.directed => {
                        let (a, b) = initial[rng.index(initial.len())];
                        let (a, b) = if rng.chance(1, 2) { (a, b) } else { (b, a) };
                        if kind == 0 {
                            if !free(&(a, b), &touched) {
                                continue;
                            }
                            touched.insert((a, b));
                            touched.insert((b, a));
                            deltas.push(Delta::set_weight(name(a), name(b), w(rng)));
                        } else {
                            if touched.contains(&(a, b)) {
                                continue;
                            }
                            touched.insert((a, b));
                            deltas.push(Delta::set_weight_directed(name(a), name(b), w(rng)));
                        }
                        break;
                    }
                    2 if cfg.existence_changes => {
                        let a = rng.index(n);
                        let b = rng.index(n);
                        let p = (a.min(b), a.max(b));
                        if a == b || linked.contains(&p) || added.contains(&p) {
                            continue;
                        }
                        added.insert(p);
                        touched.insert((a, b));
                        touched.insert((b, a));
                        deltas.push(Delta::add_link(name(a), name(b), w(rng)));
                        break;
                    }
                    3 if cfg.existence_changes => {
                        let (a, b) = initial[rng.index(initial.len())];
                        if !free(&(a, b), &touched) {
                            continue;
                        }
                        touched.insert((a, b));
                        touched.insert((b, a));
                        deltas.push(Delta::remove_link(name(a), name(b)));
                        break;
                    }
                    _ => {}
                }
            }
        }
        if !deltas.is_empty() {
            spec.updates.push(UpdateSpec::new(format!("u{u}"), deltas));
        }
    }

    let nprops = rng.range(1, cfg.max_properties.max(1) as u64) as usize;
    for _ in 0..nprops {
        let s = rng.index(n);
        let mut d = rng.index(n - 1);
        if d >= s {
            d += 1;
        }
        let p = match rng.index(3) {
            0 => PropertySpec::reachability(name(s), Dst::router(name(d))),
            1 => {
                // Mostly a router other than the endpoints; sometimes an endpoint (trivial).
                let via = if rng.chance(1, 8) {
                    if rng.chance(1, 2) {
                        s
                    } else {
                        d
                    }
                } else {
                    rng.index(n)
                };
                PropertySpec::waypoint(name(s), Dst::router(name(d)), name(via))
            }
            _ => PropertySpec::multipath(name(s), Dst::router(name(d)), rng.range(1, 3) as u32),
        };
        spec.properties.push(p);
    }
    spec
}

/// A random lowered network.
pub fn random_network(rng: &mut Rng, cfg: &GenConfig) -> Network {
    let spec = random_spec(rng, cfg);
    Network::from_spec(&spec)
        .unwrap_or_else(|e| panic!("generated spec does not lower: {e}\n{}", spec.to_json()))
}
