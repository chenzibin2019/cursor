//! eBGP between the routers of one concrete configuration (design.md, section 9, "eBGP
//! fabrics"): the reference for [`cursor_core::ebgp`].
//!
//! The protocol is played out instead of settling routers by path length: in every round each
//! router looks at what its neighbours announced after the round before, whole AS paths
//! included, and selects anew, until a round changes nothing.

use cursor_model::{Network, PrefixId, RouterId};

use crate::brute::present;

/// Stands for every AS number on the path of an external route; no router has it.
const FOREIGN: u32 = 0;

/// A route a router forwards over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    /// The AS path as the router received it, the nearest AS first.
    pub path: Vec<u32>,
    /// The neighbour that announced it; `None` for the router's own external route.
    pub from: Option<RouterId>,
}

/// The routes of all routers to one prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathVector {
    /// Per router: the routes it forwards over, in order of preference; it announces the first.
    /// Empty if it has none.
    pub tables: Vec<Vec<Route>>,
}

impl PathVector {
    /// The stable state for `prefix` in the configuration `applied` (indexed by update id),
    /// starting without any route.
    pub fn new(net: &Network, applied: &[bool], prefix: PrefixId, ecmp: bool) -> PathVector {
        let empty = PathVector {
            tables: vec![Vec::new(); net.num_routers()],
        };
        empty.settle(net, applied, prefix, ecmp)
    }

    /// The stable state for `prefix` in the configuration `applied`, starting from the routes in
    /// `self`, such as those of the configuration before.
    pub fn settle(
        mut self,
        net: &Network,
        applied: &[bool],
        prefix: PrefixId,
        ecmp: bool,
    ) -> PathVector {
        let n = net.num_routers();
        let mut neighbours: Vec<Vec<RouterId>> = vec![Vec::new(); n];
        for s in &net.ebgp {
            if present(s.presence, applied) {
                neighbours[s.a as usize].push(s.b);
                neighbours[s.b as usize].push(s.a);
            }
        }
        let mut external: Vec<Option<u32>> = vec![None; n];
        for e in &net.externals {
            if e.prefix == prefix && present(e.presence, applied) {
                let old = external[e.router as usize].replace(e.attrs.as_path_len);
                assert!(old.is_none(), "presences of one external route overlap");
            }
        }
        for l in &mut neighbours {
            l.sort_unstable();
        }
        let asn = |r: RouterId| net.asns[r as usize].expect("a router with a session has a number");

        let select = |r: RouterId, tables: &[Vec<Route>]| {
            let own = external[r as usize].map(|len| Route {
                path: vec![FOREIGN; len as usize],
                from: None,
            });
            let mut routes: Vec<Route> = own.into_iter().collect();
            for &m in &neighbours[r as usize] {
                let Some(best) = tables[m as usize].first() else {
                    continue;
                };
                let mut path = vec![asn(m)];
                path.extend_from_slice(&best.path);
                if !path.contains(&asn(r)) {
                    routes.push(Route {
                        path,
                        from: Some(m),
                    });
                }
            }
            let shortest = routes.iter().map(|r| r.path.len()).min();
            routes.retain(|r| Some(r.path.len()) == shortest);
            if !ecmp {
                routes.truncate(1);
            }
            routes
        };

        // Routers with a neighbour that announced something new in the round before; the others
        // would select what they have.
        let mut heard: Vec<bool> = vec![true; n];
        // A path visits a router at most once, so after `n` rounds nothing is left of the routes
        // in `self`, and after `n` more the shortest paths have reached every router.
        for _ in 0..2 * n + 2 {
            let mut changed: Vec<(RouterId, Vec<Route>)> = Vec::new();
            for r in (0..n as RouterId).filter(|&r| heard[r as usize]) {
                let table = select(r, &self.tables);
                if table != self.tables[r as usize] {
                    changed.push((r, table));
                }
            }
            if changed.is_empty() {
                return self;
            }
            heard.fill(false);
            for (r, table) in changed {
                self.tables[r as usize] = table;
                for &m in &neighbours[r as usize] {
                    heard[m as usize] = true;
                }
            }
        }
        panic!("eBGP reaches no stable state");
    }

    /// True if some forwarding path from `x` leaves the network without visiting `via`.
    pub fn some_path_avoids(&self, x: RouterId, via: RouterId) -> bool {
        x != via
            && self.tables[x as usize].iter().any(|r| match r.from {
                Some(y) => self.some_path_avoids(y, via),
                None => true,
            })
    }

    /// Number of distinct forwarding paths from `x`, saturating at `cap`.
    pub fn paths(&self, x: RouterId, cap: u64) -> u64 {
        let mut n = 0u64;
        for r in &self.tables[x as usize] {
            n = (n + r.from.map_or(1, |y| self.paths(y, cap))).min(cap);
        }
        n
    }
}
