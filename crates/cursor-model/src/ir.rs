//! The lowered IR: every configuration element as a guarded fact (design.md, section 4,
//! "Lowered IR").
//!
//! Nothing here evaluates a configuration at a concrete assignment of the update variables
//! (design.md, ground rule 1): presences are data for the symbolic engine, not predicates.

use serde::{Deserialize, Serialize};
use smallvec::SmallVec;

/// Dense router index (position in [`Network::routers`]).
pub type RouterId = u32;
/// Dense update index (position in [`Network::updates`]).
pub type UpdateId = u32;
/// Dense prefix index (position in [`Network::prefixes`]).
pub type PrefixId = u32;
/// Dense directed-link index (position in [`Network::links`]).
pub type LinkId = u32;

/// Smallest allowed IGP link weight.
pub const MIN_WEIGHT: u32 = 1;
/// Largest allowed IGP link weight (2^24 - 1), so that path costs over long paths stay far from
/// overflowing `u64`.
pub const MAX_WEIGHT: u32 = 16_777_215;

/// AS numbers no router may have: AS 0 (RFC 7607) and the last numbers of the two-octet and the
/// four-octet range (RFC 7300).
pub const RESERVED_ASNS: [u32; 3] = [0, 65_535, u32::MAX];

/// When a configuration element exists, in terms of one update variable `v_u`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Presence {
    /// In every configuration state (guard TRUE).
    Always,
    /// Only while the update is not applied (guard `NOT v_u`).
    Before(UpdateId),
    /// Only once the update is applied (guard `v_u`).
    After(UpdateId),
}

impl Presence {
    /// The update this presence depends on, if any.
    pub fn update(self) -> Option<UpdateId> {
        match self {
            Presence::Always => None,
            Presence::Before(u) | Presence::After(u) => Some(u),
        }
    }
    /// True for [`Presence::Always`].
    pub fn is_always(self) -> bool {
        self == Presence::Always
    }
}

/// A directed IGP link with its weight in each configuration state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// Tail router.
    pub from: RouterId,
    /// Head router.
    pub to: RouterId,
    /// Weight per presence. Presences are pairwise exclusive; in states covered by none of them
    /// the link does not exist.
    pub weights: SmallVec<[(u32, Presence); 2]>,
}

impl Link {
    /// True if the link exists in every configuration state: it has an `Always` weight, or a
    /// `Before(u)` and an `After(u)` weight for the same update (a weight change).
    pub fn always_exists(&self) -> bool {
        let mut before = None;
        let mut after = None;
        for &(_, p) in &self.weights {
            match p {
                Presence::Always => return true,
                Presence::Before(u) => before = Some(u),
                Presence::After(u) => after = Some(u),
            }
        }
        before.is_some() && before == after
    }
}

/// Kind of an iBGP session.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    /// Plain iBGP peers.
    Peer,
    /// `b` is a route-reflector client of `a`.
    Client,
}

/// An iBGP session fact.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SessionFact {
    /// First router (the reflector for a client session).
    pub a: RouterId,
    /// Second router (the client for a client session).
    pub b: RouterId,
    /// Peer or client.
    pub kind: SessionKind,
    /// When the session exists.
    pub presence: Presence,
}

/// An eBGP session fact: a single-hop session over a cable of its own between two routers of
/// different ASes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct EbgpFact {
    /// One router.
    pub a: RouterId,
    /// The other router.
    pub b: RouterId,
    /// When the session, and with it the cable, exists.
    pub presence: Presence,
}

/// BGP attributes of an external route.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RouteAttrs {
    /// Local preference (higher is better).
    pub local_pref: u32,
    /// AS-path length (shorter is better).
    pub as_path_len: u32,
    /// Origin code (lower is better).
    pub origin: u8,
    /// Multi-exit discriminator (lower is better).
    pub med: u32,
}

impl Default for RouteAttrs {
    fn default() -> Self {
        RouteAttrs {
            local_pref: 100,
            as_path_len: 0,
            origin: 0,
            med: 0,
        }
    }
}

/// An external route fact: `router` originates `prefix`, or learns it over eBGP from outside
/// the modelled network, with these attributes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ExternalFact {
    /// Egress router.
    pub router: RouterId,
    /// Prefix.
    pub prefix: PrefixId,
    /// Attributes.
    pub attrs: RouteAttrs,
    /// When the route is announced.
    pub presence: Presence,
}

/// Destination of a property instance.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Target {
    /// An internal destination: the router itself.
    Router(RouterId),
    /// An external prefix.
    Prefix(PrefixId),
}

/// What a property instance asks for.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PropertyKind {
    /// Some forwarding path exists.
    Reachability,
    /// Every forwarding path traverses `via`.
    Waypoint {
        /// The waypoint router.
        via: RouterId,
    },
    /// At least `min_paths` distinct forwarding paths exist.
    MultiPath {
        /// Required number of paths (at least 1).
        min_paths: u32,
    },
}

/// One property instance: no wildcards.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Property {
    /// Source router.
    pub src: RouterId,
    /// Destination.
    pub dst: Target,
    /// Kind.
    pub kind: PropertyKind,
}

/// Compressed sparse rows: for each router, a sorted list of directed link ids.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Csr {
    offsets: Vec<u32>,
    items: Vec<LinkId>,
}

impl Csr {
    /// Builds the rows from `(row, item)` pairs; items inside a row are in ascending order.
    fn build(rows: usize, pairs: impl Iterator<Item = (u32, u32)> + Clone) -> Csr {
        let mut offsets = vec![0u32; rows + 1];
        for (r, _) in pairs.clone() {
            offsets[r as usize + 1] += 1;
        }
        for i in 0..rows {
            offsets[i + 1] += offsets[i];
        }
        let mut fill = offsets.clone();
        let mut items = vec![0; offsets[rows] as usize];
        // `pairs` yields items in ascending order, so every row ends up sorted.
        for (r, x) in pairs {
            items[fill[r as usize] as usize] = x;
            fill[r as usize] += 1;
        }
        Csr { offsets, items }
    }

    /// Number of rows (routers).
    pub fn rows(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    /// The link ids of router `r`, ascending.
    pub fn get(&self, r: RouterId) -> &[LinkId] {
        let r = r as usize;
        &self.items[self.offsets[r] as usize..self.offsets[r + 1] as usize]
    }
}

/// The lowered network.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Network {
    /// Router names, indexed by [`RouterId`].
    pub routers: Vec<String>,
    /// AS number of every router, indexed by [`RouterId`]; `None` where the spec gives none.
    pub asns: Vec<Option<u32>>,
    /// Update names, indexed by [`UpdateId`].
    pub updates: Vec<String>,
    /// Prefix names, indexed by [`PrefixId`], in order of first appearance (initial external
    /// routes, then the deltas of the updates in order).
    pub prefixes: Vec<String>,
    /// Directed links, indexed by [`LinkId`]. Link `i` of the spec becomes `2i` (`a -> b`) and
    /// `2i + 1` (`b -> a`); links added by updates follow, two per `add_link`, in update order.
    pub links: Vec<Link>,
    /// Session facts: initial sessions in spec order, then facts created by updates in update
    /// order.
    pub sessions: Vec<SessionFact>,
    /// eBGP session facts, ordered like `sessions`. The two routers of a fact have AS numbers,
    /// and different ones.
    pub ebgp: Vec<EbgpFact>,
    /// External route facts, ordered like `sessions`.
    pub externals: Vec<ExternalFact>,
    /// Property instances. Each property of the spec is expanded in spec order; a wildcard source
    /// iterates routers in ascending id (outer loop) and a wildcard destination iterates routers
    /// or prefixes in ascending id (inner loop). Wildcard pairs with `src == dst` are skipped, and
    /// an instance equal to an earlier one is dropped.
    pub properties: Vec<Property>,
}

impl Network {
    /// Number of routers.
    pub fn num_routers(&self) -> usize {
        self.routers.len()
    }
    /// Number of updates.
    pub fn num_updates(&self) -> usize {
        self.updates.len()
    }
    /// Number of prefixes.
    pub fn num_prefixes(&self) -> usize {
        self.prefixes.len()
    }
    /// Number of directed links.
    pub fn num_links(&self) -> usize {
        self.links.len()
    }

    /// Name of a router.
    pub fn router_name(&self, r: RouterId) -> &str {
        &self.routers[r as usize]
    }
    /// Name of an update.
    pub fn update_name(&self, u: UpdateId) -> &str {
        &self.updates[u as usize]
    }
    /// Name of a prefix.
    pub fn prefix_name(&self, p: PrefixId) -> &str {
        &self.prefixes[p as usize]
    }
    /// Router id by name (linear search; for tests and diagnostics).
    pub fn find_router(&self, name: &str) -> Option<RouterId> {
        self.routers
            .iter()
            .position(|r| r == name)
            .map(|i| i as u32)
    }
    /// Update id by name (linear search; for tests and diagnostics).
    pub fn find_update(&self, name: &str) -> Option<UpdateId> {
        self.updates
            .iter()
            .position(|r| r == name)
            .map(|i| i as u32)
    }
    /// Prefix id by name (linear search; for tests and diagnostics).
    pub fn find_prefix(&self, name: &str) -> Option<PrefixId> {
        self.prefixes
            .iter()
            .position(|r| r == name)
            .map(|i| i as u32)
    }

    /// A target as text: the router name, or `prefix <name>`.
    pub fn describe_target(&self, t: Target) -> String {
        match t {
            Target::Router(r) => self.router_name(r).to_string(),
            Target::Prefix(p) => format!("prefix {}", self.prefix_name(p)),
        }
    }

    /// A property instance as text, for example `waypoint R3 -> R1 via R2` or
    /// `reachability R2 -> prefix d`.
    pub fn describe_property(&self, p: &Property) -> String {
        let src = self.router_name(p.src);
        let dst = self.describe_target(p.dst);
        match p.kind {
            PropertyKind::Reachability => format!("reachability {src} -> {dst}"),
            PropertyKind::Waypoint { via } => {
                format!("waypoint {src} -> {dst} via {}", self.router_name(via))
            }
            PropertyKind::MultiPath { min_paths } => {
                format!("multipath {src} -> {dst} with at least {min_paths} paths")
            }
        }
    }

    /// A presence as text: `always`, `before <update>` or `after <update>`.
    pub fn describe_presence(&self, p: Presence) -> String {
        match p {
            Presence::Always => "always".to_string(),
            Presence::Before(u) => format!("before {}", self.update_name(u)),
            Presence::After(u) => format!("after {}", self.update_name(u)),
        }
    }

    /// Incoming directed links per router (`to` as the row), ascending link id.
    pub fn incoming(&self) -> Csr {
        Csr::build(
            self.routers.len(),
            self.links.iter().enumerate().map(|(i, l)| (l.to, i as u32)),
        )
    }

    /// Outgoing directed links per router (`from` as the row), ascending link id.
    pub fn outgoing(&self) -> Csr {
        Csr::build(
            self.routers.len(),
            self.links
                .iter()
                .enumerate()
                .map(|(i, l)| (l.from, i as u32)),
        )
    }

    /// True if some link weight depends on an update (a weight changes, or a link is added or
    /// removed).
    pub fn igp_is_dynamic(&self) -> bool {
        self.links
            .iter()
            .any(|l| l.weights.iter().any(|&(_, p)| !p.is_always()))
    }

    /// True if some directed link is absent in some configuration state (added or removed by an
    /// update). Weight changes alone do not count.
    pub fn links_change_existence(&self) -> bool {
        self.links.iter().any(|l| !l.always_exists())
    }

    /// True if some iBGP session, eBGP session or external route depends on an update.
    pub fn bgp_is_dynamic(&self) -> bool {
        self.sessions.iter().any(|s| !s.presence.is_always())
            || self.ebgp.iter().any(|s| !s.presence.is_always())
            || self.externals.iter().any(|e| !e.presence.is_always())
    }
}
