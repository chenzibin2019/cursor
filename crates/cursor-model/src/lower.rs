//! Lowering a [`Spec`] to a [`Network`], with validation (design.md, section 4).
//!
//! An unchanged element gets `Always`. An element changed by update `u` becomes two facts, the
//! old one `Before(u)` and the new one `After(u)`; an element added by `u` gets `After(u)`, one
//! removed by `u` gets `Before(u)`. Every element may be touched by at most one update, which is
//! what makes these single-variable presences exact (plan, assumption 2).

// Lookup tables only, never iterated, so the faster hash cannot change a result. A large
// instance does several million lookups here.
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use smallvec::smallvec;

use crate::error::ModelError;
use crate::ir::*;
use crate::spec::*;

type Result<T> = std::result::Result<T, ModelError>;

fn pair_key(a: RouterId, b: RouterId) -> (RouterId, RouterId) {
    (a.min(b), a.max(b))
}

fn check_weight(weight: u32, context: impl FnOnce() -> String) -> Result<()> {
    if (MIN_WEIGHT..=MAX_WEIGHT).contains(&weight) {
        Ok(())
    } else {
        Err(ModelError::WeightOutOfRange {
            weight,
            context: context(),
        })
    }
}

/// A mutable element seen so far: index of its current fact and the update that touched it.
#[derive(Copy, Clone)]
struct Slot {
    index: u32,
    touched: Option<UpdateId>,
}

struct Lowerer<'a> {
    spec: &'a Spec,
    router_ids: HashMap<&'a str, RouterId>,
    prefix_ids: HashMap<&'a str, PrefixId>,
    net: Network,
    /// Unordered router pair -> id of the first of its two directed links (`2k`); `2k + 1` is the
    /// reverse direction.
    link_pairs: HashMap<(RouterId, RouterId), u32>,
    /// Per directed link: the update that touched it.
    link_touched: Vec<Option<UpdateId>>,
    session_pairs: HashMap<(RouterId, RouterId), Slot>,
    ebgp_pairs: HashMap<(RouterId, RouterId), Slot>,
    external_keys: HashMap<(RouterId, PrefixId), Slot>,
}

impl<'a> Lowerer<'a> {
    fn router(&self, name: &str, context: impl FnOnce() -> String) -> Result<RouterId> {
        self.router_ids
            .get(name)
            .copied()
            .ok_or_else(|| ModelError::UnknownRouter {
                name: name.to_string(),
                context: context(),
            })
    }

    fn pair(&self, a: &str, b: &str, context: &dyn Fn() -> String) -> Result<(RouterId, RouterId)> {
        let ia = self.router(a, context)?;
        let ib = self.router(b, context)?;
        if ia == ib {
            return Err(ModelError::SelfLoop {
                router: a.to_string(),
                context: context(),
            });
        }
        Ok((ia, ib))
    }

    /// The routers of an iBGP session. AS numbers are optional for iBGP; two that are given must
    /// agree.
    fn ibgp_pair(
        &self,
        s: &SessionSpec,
        context: &dyn Fn() -> String,
    ) -> Result<(RouterId, RouterId)> {
        let (a, b) = self.pair(&s.a, &s.b, context)?;
        match (self.net.asns[a as usize], self.net.asns[b as usize]) {
            (Some(asn_a), Some(asn_b)) if asn_a != asn_b => Err(ModelError::WrongSessionType {
                a: s.a.clone(),
                asn_a,
                b: s.b.clone(),
                asn_b,
                context: context(),
            }),
            _ => Ok((a, b)),
        }
    }

    /// The routers of an eBGP session. Both need an AS number, and different ones.
    fn ebgp_pair(
        &self,
        s: &RouterPair,
        context: &dyn Fn() -> String,
    ) -> Result<(RouterId, RouterId)> {
        let (a, b) = self.pair(&s.a, &s.b, context)?;
        let asn = |name: &str, r: RouterId| {
            self.net.asns[r as usize].ok_or_else(|| ModelError::MissingAsn {
                router: name.to_string(),
                context: context(),
            })
        };
        let (asn_a, asn_b) = (asn(&s.a, a)?, asn(&s.b, b)?);
        if asn_a == asn_b {
            return Err(ModelError::WrongSessionType {
                a: s.a.clone(),
                asn_a,
                b: s.b.clone(),
                asn_b,
                context: context(),
            });
        }
        Ok((a, b))
    }

    fn prefix_or_insert(&mut self, name: &'a str) -> PrefixId {
        if let Some(&p) = self.prefix_ids.get(name) {
            return p;
        }
        let p = self.net.prefixes.len() as PrefixId;
        self.net.prefixes.push(name.to_string());
        self.prefix_ids.insert(name, p);
        p
    }

    fn update_name(&self, u: UpdateId) -> String {
        self.net.updates[u as usize].clone()
    }

    fn touched_twice(&self, element: String, first: UpdateId, second: UpdateId) -> ModelError {
        ModelError::TouchedTwice {
            element,
            first: self.update_name(first),
            second: self.update_name(second),
        }
    }

    /// The directed link `from -> to` if the pair has links at all.
    fn directed(&self, from: RouterId, to: RouterId) -> Option<LinkId> {
        let base = *self.link_pairs.get(&pair_key(from, to))?;
        Some(if self.net.links[base as usize].from == from {
            base
        } else {
            base + 1
        })
    }

    fn push_link_pair(&mut self, a: RouterId, b: RouterId, ab: u32, ba: u32, p: Presence) {
        let base = self.net.links.len() as u32;
        self.net.links.push(Link {
            from: a,
            to: b,
            weights: smallvec![(ab, p)],
        });
        self.net.links.push(Link {
            from: b,
            to: a,
            weights: smallvec![(ba, p)],
        });
        self.link_touched.push(p.update());
        self.link_touched.push(p.update());
        self.link_pairs.insert(pair_key(a, b), base);
    }

    fn lower_initial(&mut self) -> Result<()> {
        let spec = self.spec;
        for (i, name) in spec.routers.iter().enumerate() {
            if self.router_ids.insert(name, i as RouterId).is_some() {
                return Err(ModelError::DuplicateRouter { name: name.clone() });
            }
        }
        self.net.routers = spec.routers.clone();

        self.net.asns = vec![None; spec.routers.len()];
        for (i, s) in spec.asns.iter().enumerate() {
            let router = self.router(&s.router, || format!("AS number {i}"))?;
            if RESERVED_ASNS.contains(&s.asn) {
                return Err(ModelError::ReservedAsn {
                    router: s.router.clone(),
                    asn: s.asn,
                });
            }
            if self.net.asns[router as usize].replace(s.asn).is_some() {
                return Err(ModelError::DuplicateAsn {
                    router: s.router.clone(),
                });
            }
        }

        let mut update_names = HashSet::default();
        update_names.reserve(spec.updates.len());
        for u in &spec.updates {
            if !update_names.insert(u.id.as_str()) {
                return Err(ModelError::DuplicateUpdate { name: u.id.clone() });
            }
        }
        self.net.updates = spec.updates.iter().map(|u| u.id.clone()).collect();

        for (i, l) in spec.links.iter().enumerate() {
            let ctx = || format!("link {i} ({}-{})", l.a, l.b);
            let (a, b) = self.pair(&l.a, &l.b, &ctx)?;
            let (ab, ba) = l
                .directed_weights()
                .ok_or_else(|| ModelError::BadLinkWeights { context: ctx() })?;
            check_weight(ab, ctx)?;
            check_weight(ba, ctx)?;
            if self.link_pairs.contains_key(&pair_key(a, b)) {
                return Err(ModelError::DuplicateLink {
                    a: l.a.clone(),
                    b: l.b.clone(),
                });
            }
            self.push_link_pair(a, b, ab, ba, Presence::Always);
        }

        for (i, s) in spec.ibgp.iter().enumerate() {
            let ctx = || format!("iBGP session {i} ({}-{})", s.a, s.b);
            let (a, b) = self.ibgp_pair(s, &ctx)?;
            if self.session_pairs.contains_key(&pair_key(a, b)) {
                return Err(ModelError::DuplicateSession {
                    a: s.a.clone(),
                    b: s.b.clone(),
                });
            }
            let index = self.net.sessions.len() as u32;
            self.net.sessions.push(SessionFact {
                a,
                b,
                kind: s.kind,
                presence: Presence::Always,
            });
            self.session_pairs.insert(
                pair_key(a, b),
                Slot {
                    index,
                    touched: None,
                },
            );
        }

        for (i, s) in spec.ebgp.iter().enumerate() {
            let ctx = || format!("eBGP session {i} ({}-{})", s.a, s.b);
            let (a, b) = self.ebgp_pair(s, &ctx)?;
            if self.ebgp_pairs.contains_key(&pair_key(a, b)) {
                return Err(ModelError::DuplicateEbgp {
                    a: s.a.clone(),
                    b: s.b.clone(),
                });
            }
            let index = self.net.ebgp.len() as u32;
            self.net.ebgp.push(EbgpFact {
                a,
                b,
                presence: Presence::Always,
            });
            self.ebgp_pairs.insert(
                pair_key(a, b),
                Slot {
                    index,
                    touched: None,
                },
            );
        }

        for (i, e) in spec.external.iter().enumerate() {
            let router = self.router(&e.router, || {
                format!("external route {i} (prefix \"{}\")", e.prefix)
            })?;
            let prefix = self.prefix_or_insert(&e.prefix);
            if self.external_keys.contains_key(&(router, prefix)) {
                return Err(ModelError::DuplicateExternal {
                    router: e.router.clone(),
                    prefix: e.prefix.clone(),
                });
            }
            let index = self.net.externals.len() as u32;
            self.net.externals.push(ExternalFact {
                router,
                prefix,
                attrs: e.attrs(),
                presence: Presence::Always,
            });
            self.external_keys.insert(
                (router, prefix),
                Slot {
                    index,
                    touched: None,
                },
            );
        }
        Ok(())
    }

    fn lower_delta(&mut self, u: UpdateId, d: &'a Delta) -> Result<()> {
        let spec = self.spec;
        let uname = &spec.updates[u as usize].id;
        let ctx = || format!("update \"{uname}\"");
        match d {
            Delta::SetWeight(sw) => {
                let (a, b) = self.pair(&sw.a, &sw.b, &ctx)?;
                check_weight(sw.weight, ctx)?;
                let element = || {
                    if sw.directed {
                        format!("directed link {}->{}", sw.a, sw.b)
                    } else {
                        format!("link {}-{}", sw.a, sw.b)
                    }
                };
                let Some(ab) = self.directed(a, b) else {
                    return Err(ModelError::Missing {
                        element: element(),
                        update: uname.clone(),
                    });
                };
                let ids: &[LinkId] = if sw.directed { &[ab] } else { &[ab, ab ^ 1] };
                for &id in ids {
                    if let Some(t) = self.link_touched[id as usize] {
                        return Err(self.touched_twice(element(), t, u));
                    }
                }
                for &id in ids {
                    let link = &mut self.net.links[id as usize];
                    let old = link.weights[0].0;
                    link.weights[0] = (old, Presence::Before(u));
                    link.weights.push((sw.weight, Presence::After(u)));
                    self.link_touched[id as usize] = Some(u);
                }
            }
            Delta::AddLink(l) => {
                let (a, b) = self.pair(&l.a, &l.b, &ctx)?;
                let (wab, wba) = l
                    .directed_weights()
                    .ok_or_else(|| ModelError::BadLinkWeights { context: ctx() })?;
                check_weight(wab, ctx)?;
                check_weight(wba, ctx)?;
                let element = || format!("link {}-{}", l.a, l.b);
                if let Some(ab) = self.directed(a, b) {
                    for id in [ab, ab ^ 1] {
                        if let Some(t) = self.link_touched[id as usize] {
                            return Err(self.touched_twice(element(), t, u));
                        }
                    }
                    return Err(ModelError::AlreadyExists {
                        element: element(),
                        update: uname.clone(),
                    });
                }
                self.push_link_pair(a, b, wab, wba, Presence::After(u));
            }
            Delta::RemoveLink(p) => {
                let (a, b) = self.pair(&p.a, &p.b, &ctx)?;
                let element = || format!("link {}-{}", p.a, p.b);
                let Some(ab) = self.directed(a, b) else {
                    return Err(ModelError::Missing {
                        element: element(),
                        update: uname.clone(),
                    });
                };
                for id in [ab, ab ^ 1] {
                    if let Some(t) = self.link_touched[id as usize] {
                        return Err(self.touched_twice(element(), t, u));
                    }
                }
                for id in [ab, ab ^ 1] {
                    let link = &mut self.net.links[id as usize];
                    link.weights[0].1 = Presence::Before(u);
                    self.link_touched[id as usize] = Some(u);
                }
            }
            Delta::AddSession(s) | Delta::SetSession(s) => {
                let is_set = matches!(d, Delta::SetSession(_));
                let (a, b) = self.ibgp_pair(s, &ctx)?;
                let element = || format!("iBGP session {}-{}", s.a, s.b);
                let key = pair_key(a, b);
                let existing = self.session_pairs.get(&key).copied();
                if let Some(Slot {
                    touched: Some(t), ..
                }) = existing
                {
                    return Err(self.touched_twice(element(), t, u));
                }
                match (existing, is_set) {
                    (Some(_), false) => {
                        return Err(ModelError::AlreadyExists {
                            element: element(),
                            update: uname.clone(),
                        })
                    }
                    (None, true) => {
                        return Err(ModelError::Missing {
                            element: element(),
                            update: uname.clone(),
                        })
                    }
                    (Some(slot), true) => {
                        self.net.sessions[slot.index as usize].presence = Presence::Before(u);
                    }
                    (None, false) => {}
                }
                let index = self.net.sessions.len() as u32;
                self.net.sessions.push(SessionFact {
                    a,
                    b,
                    kind: s.kind,
                    presence: Presence::After(u),
                });
                self.session_pairs.insert(
                    key,
                    Slot {
                        index,
                        touched: Some(u),
                    },
                );
            }
            Delta::RemoveSession(p) => {
                let (a, b) = self.pair(&p.a, &p.b, &ctx)?;
                let element = || format!("iBGP session {}-{}", p.a, p.b);
                let key = pair_key(a, b);
                let Some(slot) = self.session_pairs.get(&key).copied() else {
                    return Err(ModelError::Missing {
                        element: element(),
                        update: uname.clone(),
                    });
                };
                if let Some(t) = slot.touched {
                    return Err(self.touched_twice(element(), t, u));
                }
                self.net.sessions[slot.index as usize].presence = Presence::Before(u);
                self.session_pairs.insert(
                    key,
                    Slot {
                        index: slot.index,
                        touched: Some(u),
                    },
                );
            }
            Delta::AddEbgp(s) => {
                let (a, b) = self.ebgp_pair(s, &ctx)?;
                let element = || format!("eBGP session {}-{}", s.a, s.b);
                let key = pair_key(a, b);
                match self.ebgp_pairs.get(&key) {
                    Some(&Slot {
                        touched: Some(t), ..
                    }) => return Err(self.touched_twice(element(), t, u)),
                    Some(_) => {
                        return Err(ModelError::AlreadyExists {
                            element: element(),
                            update: uname.clone(),
                        })
                    }
                    None => {}
                }
                let index = self.net.ebgp.len() as u32;
                self.net.ebgp.push(EbgpFact {
                    a,
                    b,
                    presence: Presence::After(u),
                });
                self.ebgp_pairs.insert(
                    key,
                    Slot {
                        index,
                        touched: Some(u),
                    },
                );
            }
            Delta::RemoveEbgp(s) => {
                let (a, b) = self.pair(&s.a, &s.b, &ctx)?;
                let element = || format!("eBGP session {}-{}", s.a, s.b);
                let key = pair_key(a, b);
                let Some(slot) = self.ebgp_pairs.get(&key).copied() else {
                    return Err(ModelError::Missing {
                        element: element(),
                        update: uname.clone(),
                    });
                };
                if let Some(t) = slot.touched {
                    return Err(self.touched_twice(element(), t, u));
                }
                self.net.ebgp[slot.index as usize].presence = Presence::Before(u);
                self.ebgp_pairs.insert(
                    key,
                    Slot {
                        index: slot.index,
                        touched: Some(u),
                    },
                );
            }
            Delta::AddExternal(e) | Delta::SetExternal(e) => {
                let is_set = matches!(d, Delta::SetExternal(_));
                let router = self.router(&e.router, ctx)?;
                let element =
                    || format!("external route for prefix \"{}\" at {}", e.prefix, e.router);
                let prefix = if is_set {
                    match self.prefix_ids.get(e.prefix.as_str()) {
                        Some(&p) => p,
                        None => {
                            return Err(ModelError::Missing {
                                element: element(),
                                update: uname.clone(),
                            })
                        }
                    }
                } else {
                    self.prefix_or_insert(&e.prefix)
                };
                let key = (router, prefix);
                let existing = self.external_keys.get(&key).copied();
                if let Some(Slot {
                    touched: Some(t), ..
                }) = existing
                {
                    return Err(self.touched_twice(element(), t, u));
                }
                match (existing, is_set) {
                    (Some(_), false) => {
                        return Err(ModelError::AlreadyExists {
                            element: element(),
                            update: uname.clone(),
                        })
                    }
                    (None, true) => {
                        return Err(ModelError::Missing {
                            element: element(),
                            update: uname.clone(),
                        })
                    }
                    (Some(slot), true) => {
                        self.net.externals[slot.index as usize].presence = Presence::Before(u);
                    }
                    (None, false) => {}
                }
                let index = self.net.externals.len() as u32;
                self.net.externals.push(ExternalFact {
                    router,
                    prefix,
                    attrs: e.attrs(),
                    presence: Presence::After(u),
                });
                self.external_keys.insert(
                    key,
                    Slot {
                        index,
                        touched: Some(u),
                    },
                );
            }
            Delta::RemoveExternal(k) => {
                let router = self.router(&k.router, ctx)?;
                let element =
                    || format!("external route for prefix \"{}\" at {}", k.prefix, k.router);
                let slot = self
                    .prefix_ids
                    .get(k.prefix.as_str())
                    .and_then(|&p| self.external_keys.get(&(router, p)).map(|s| (p, *s)));
                let Some((prefix, slot)) = slot else {
                    return Err(ModelError::Missing {
                        element: element(),
                        update: uname.clone(),
                    });
                };
                if let Some(t) = slot.touched {
                    return Err(self.touched_twice(element(), t, u));
                }
                self.net.externals[slot.index as usize].presence = Presence::Before(u);
                self.external_keys.insert(
                    (router, prefix),
                    Slot {
                        index: slot.index,
                        touched: Some(u),
                    },
                );
            }
        }
        Ok(())
    }

    fn lower_properties(&mut self) -> Result<()> {
        let spec = self.spec;
        let mut seen = HashSet::default();
        for (index, p) in spec.properties.iter().enumerate() {
            let ctx = || format!("property {index}");
            let bad = |reason: &str| ModelError::BadProperty {
                index,
                reason: reason.to_string(),
            };
            let (src, dst, prefix) = p.endpoints();
            let kind = match p {
                PropertySpec::Reachability(_) => PropertyKind::Reachability,
                PropertySpec::Waypoint(w) => {
                    if w.via == WILDCARD {
                        return Err(bad("\"via\" cannot be a wildcard"));
                    }
                    PropertyKind::Waypoint {
                        via: self.router(&w.via, ctx)?,
                    }
                }
                PropertySpec::Multipath(m) => {
                    if m.min_paths == 0 {
                        return Err(bad("\"min_paths\" must be at least 1"));
                    }
                    PropertyKind::MultiPath {
                        min_paths: m.min_paths,
                    }
                }
            };
            let srcs: Vec<RouterId> = if src == WILDCARD {
                (0..self.net.routers.len() as RouterId).collect()
            } else {
                vec![self.router(src, ctx)?]
            };
            let dsts: Vec<Target> = match (dst, prefix) {
                (Some(d), None) if d == WILDCARD => (0..self.net.routers.len() as RouterId)
                    .map(Target::Router)
                    .collect(),
                (Some(d), None) => {
                    let r = self.router(d, ctx)?;
                    if src != WILDCARD && srcs[0] == r {
                        return Err(bad("source and destination are the same router"));
                    }
                    vec![Target::Router(r)]
                }
                (None, Some(x)) if x == WILDCARD => (0..self.net.prefixes.len() as PrefixId)
                    .map(Target::Prefix)
                    .collect(),
                (None, Some(x)) => match self.prefix_ids.get(x) {
                    Some(&id) => vec![Target::Prefix(id)],
                    None => {
                        return Err(ModelError::UnknownPrefix {
                            name: x.to_string(),
                            context: ctx(),
                        })
                    }
                },
                _ => return Err(bad("give exactly one of \"dst\" and \"prefix\"")),
            };
            for &s in &srcs {
                for &d in &dsts {
                    if d == Target::Router(s) {
                        continue;
                    }
                    let prop = Property {
                        src: s,
                        dst: d,
                        kind,
                    };
                    if seen.insert(prop) {
                        self.net.properties.push(prop);
                    }
                }
            }
        }
        Ok(())
    }
}

impl Network {
    /// Lowers and validates a spec. See [`ModelError`] for everything that is rejected.
    pub fn from_spec(spec: &Spec) -> Result<Network> {
        let mut l = Lowerer {
            spec,
            router_ids: HashMap::default(),
            prefix_ids: HashMap::default(),
            net: Network::default(),
            link_pairs: HashMap::default(),
            link_touched: Vec::new(),
            session_pairs: HashMap::default(),
            ebgp_pairs: HashMap::default(),
            external_keys: HashMap::default(),
        };
        // Sessions dominate a large instance: size their tables once.
        l.session_pairs.reserve(spec.ibgp.len());
        l.net.sessions.reserve(spec.ibgp.len() + spec.updates.len());
        l.lower_initial()?;
        for (u, upd) in spec.updates.iter().enumerate() {
            for d in &upd.deltas {
                l.lower_delta(u as UpdateId, d)?;
            }
        }
        l.lower_properties()?;
        Ok(l.net)
    }

    /// Parses JSON text and lowers it.
    pub fn from_json(text: &str) -> Result<Network> {
        let spec = Spec::from_json(text).map_err(|e| ModelError::Json(e.to_string()))?;
        Network::from_spec(&spec)
    }
}
