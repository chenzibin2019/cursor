//! Test helper: the target configuration of a spec, built by applying every delta to the initial
//! configuration. It only rewrites configuration elements; it computes no routing.

use std::collections::{BTreeMap, BTreeSet};

use cursor_model::spec::{Delta, Spec};
use cursor_model::SessionKind;

/// A configuration as sorted sets of names, comparable across specs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// `(a, b, weight a -> b, weight b -> a)` with `a < b` by name.
    pub links: BTreeSet<(String, String, u32, u32)>,
    /// `(a, b, kind)`; peer sessions with `a < b` by name, client sessions reflector first.
    pub sessions: BTreeSet<(String, String, SessionKind)>,
    /// eBGP sessions `(a, b)` with `a < b` by name.
    pub ebgp: BTreeSet<(String, String)>,
    /// `(router, prefix, local_pref, as_path_len, origin, med)`.
    pub externals: BTreeSet<(String, String, u32, u32, u8, u32)>,
}

fn key(a: &str, b: &str) -> (String, String) {
    if a <= b {
        (a.to_string(), b.to_string())
    } else {
        (b.to_string(), a.to_string())
    }
}

#[derive(Default)]
struct State {
    /// Unordered pair -> directed weights keyed by tail.
    links: BTreeMap<(String, String), BTreeMap<String, u32>>,
    /// Unordered pair -> `(a, b, kind)` as written.
    sessions: BTreeMap<(String, String), (String, String, SessionKind)>,
    ebgp: BTreeSet<(String, String)>,
    externals: BTreeMap<(String, String), (u32, u32, u8, u32)>,
}

impl State {
    fn initial(spec: &Spec) -> State {
        let mut s = State::default();
        for l in &spec.links {
            let (ab, ba) = l.directed_weights().expect("well-formed link");
            let w = BTreeMap::from([(l.a.clone(), ab), (l.b.clone(), ba)]);
            assert!(
                s.links.insert(key(&l.a, &l.b), w).is_none(),
                "duplicate link"
            );
        }
        for x in &spec.ibgp {
            let v = (x.a.clone(), x.b.clone(), x.kind);
            assert!(
                s.sessions.insert(key(&x.a, &x.b), v).is_none(),
                "duplicate session"
            );
        }
        for x in &spec.ebgp {
            assert!(s.ebgp.insert(key(&x.a, &x.b)), "duplicate eBGP session");
        }
        for e in &spec.external {
            let v = (e.local_pref, e.as_path_len, e.origin, e.med);
            let k = (e.router.clone(), e.prefix.clone());
            assert!(s.externals.insert(k, v).is_none(), "duplicate route");
        }
        s
    }

    fn apply(&mut self, d: &Delta) {
        match d {
            Delta::SetWeight(w) => {
                let link = self
                    .links
                    .get_mut(&key(&w.a, &w.b))
                    .expect("set_weight: no link");
                *link.get_mut(&w.a).unwrap() = w.weight;
                if !w.directed {
                    *link.get_mut(&w.b).unwrap() = w.weight;
                }
            }
            Delta::AddLink(l) => {
                let (ab, ba) = l.directed_weights().unwrap();
                let w = BTreeMap::from([(l.a.clone(), ab), (l.b.clone(), ba)]);
                assert!(
                    self.links.insert(key(&l.a, &l.b), w).is_none(),
                    "add_link: exists"
                );
            }
            Delta::RemoveLink(p) => {
                assert!(
                    self.links.remove(&key(&p.a, &p.b)).is_some(),
                    "remove_link: none"
                );
            }
            Delta::AddSession(x) => {
                let v = (x.a.clone(), x.b.clone(), x.kind);
                assert!(
                    self.sessions.insert(key(&x.a, &x.b), v).is_none(),
                    "add_session: exists"
                );
            }
            Delta::RemoveSession(p) => {
                assert!(
                    self.sessions.remove(&key(&p.a, &p.b)).is_some(),
                    "remove_session: none"
                );
            }
            Delta::SetSession(x) => {
                let v = (x.a.clone(), x.b.clone(), x.kind);
                assert!(
                    self.sessions.insert(key(&x.a, &x.b), v).is_some(),
                    "set_session: none"
                );
            }
            Delta::AddEbgp(x) => {
                assert!(self.ebgp.insert(key(&x.a, &x.b)), "add_ebgp: exists");
            }
            Delta::RemoveEbgp(x) => {
                assert!(self.ebgp.remove(&key(&x.a, &x.b)), "remove_ebgp: none");
            }
            Delta::AddExternal(e) => {
                let v = (e.local_pref, e.as_path_len, e.origin, e.med);
                let k = (e.router.clone(), e.prefix.clone());
                assert!(
                    self.externals.insert(k, v).is_none(),
                    "add_external: exists"
                );
            }
            Delta::RemoveExternal(e) => {
                let k = (e.router.clone(), e.prefix.clone());
                assert!(self.externals.remove(&k).is_some(), "remove_external: none");
            }
            Delta::SetExternal(e) => {
                let v = (e.local_pref, e.as_path_len, e.origin, e.med);
                let k = (e.router.clone(), e.prefix.clone());
                assert!(self.externals.insert(k, v).is_some(), "set_external: none");
            }
        }
    }

    fn config(&self) -> Config {
        Config {
            links: self
                .links
                .iter()
                .map(|((a, b), w)| (a.clone(), b.clone(), w[a], w[b]))
                .collect(),
            sessions: self
                .sessions
                .values()
                .map(|(a, b, k)| match k {
                    SessionKind::Peer => {
                        let (a, b) = key(a, b);
                        (a, b, *k)
                    }
                    SessionKind::Client => (a.clone(), b.clone(), *k),
                })
                .collect(),
            ebgp: self.ebgp.clone(),
            externals: self
                .externals
                .iter()
                .map(|((r, p), &(lp, al, o, m))| (r.clone(), p.clone(), lp, al, o, m))
                .collect(),
        }
    }
}

/// The initial configuration of `spec`.
pub fn initial(spec: &Spec) -> Config {
    State::initial(spec).config()
}

/// The configuration after every update of `spec`.
pub fn target(spec: &Spec) -> Config {
    let mut s = State::initial(spec);
    for u in &spec.updates {
        for d in &u.deltas {
            s.apply(d);
        }
    }
    s.config()
}
