//! The JSON input format (design.md, section 4, "JSON spec").
//!
//! These types mirror the JSON one to one. Deltas and properties are externally tagged enums with
//! snake_case tags, so `{"set_weight": {"a": "R1", "b": "R2", "weight": 3}}` is a [`Delta`].
//! Unknown fields are rejected everywhere so that typos surface as parse errors. Nothing here is
//! validated beyond the shape of the JSON; [`crate::Network::from_spec`] does that.

use serde::{Deserialize, Serialize};

use crate::SessionKind;

/// Wildcard accepted by property `src`, `dst` and `prefix`: all routers or all prefixes.
pub const WILDCARD: &str = "*";

fn is_false(b: &bool) -> bool {
    !*b
}
fn default_local_pref() -> u32 {
    100
}
fn is_default_local_pref(v: &u32) -> bool {
    *v == 100
}
fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}
fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

/// A whole network: initial configuration, updates and properties.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    /// Router names; the position is the router id.
    pub routers: Vec<String>,
    /// AS numbers. Every router with an eBGP session needs one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asns: Vec<AsnSpec>,
    /// Bidirectional IGP links of the initial configuration.
    pub links: Vec<LinkSpec>,
    /// iBGP sessions of the initial configuration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ibgp: Vec<SessionSpec>,
    /// eBGP sessions between two routers of `routers` in the initial configuration. Each one runs
    /// over a cable of its own between its two routers, so the cable is not listed in `links`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ebgp: Vec<RouterPair>,
    /// Routes that a router originates, or learns over eBGP from outside `routers`, in the
    /// initial configuration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external: Vec<ExternalSpec>,
    /// Named updates; the position is the update id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updates: Vec<UpdateSpec>,
    /// Safety properties, possibly with wildcards.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<PropertySpec>,
}

impl Spec {
    /// A spec with these routers and nothing else.
    pub fn new<S: Into<String>>(routers: impl IntoIterator<Item = S>) -> Self {
        Spec {
            routers: routers.into_iter().map(Into::into).collect(),
            ..Spec::default()
        }
    }

    /// Parses a spec from JSON text.
    pub fn from_json(text: &str) -> Result<Spec, serde_json::Error> {
        serde_json::from_str(text)
    }

    /// Compact JSON.
    pub fn to_json(&self) -> String {
        // Serializing plain structs of strings and integers into a String cannot fail.
        serde_json::to_string(self).expect("spec serialization cannot fail")
    }

    /// Indented JSON.
    pub fn to_json_pretty(&self) -> String {
        serde_json::to_string_pretty(self).expect("spec serialization cannot fail")
    }
}

/// The AS number of a router.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AsnSpec {
    /// The router.
    pub router: String,
    /// Its AS number, 2 or 4 octets.
    pub asn: u32,
}

impl AsnSpec {
    /// `router` belongs to AS `asn`.
    pub fn new(router: impl Into<String>, asn: u32) -> Self {
        AsnSpec {
            router: router.into(),
            asn,
        }
    }
}

/// A bidirectional link. Give either `weight` (both directions) or both `weight_ab` (`a -> b`) and
/// `weight_ba` (`b -> a`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkSpec {
    /// One endpoint.
    pub a: String,
    /// The other endpoint.
    pub b: String,
    /// Weight of both directions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<u32>,
    /// Weight of `a -> b`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight_ab: Option<u32>,
    /// Weight of `b -> a`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight_ba: Option<u32>,
}

impl LinkSpec {
    /// A link with the same weight in both directions.
    pub fn new(a: impl Into<String>, b: impl Into<String>, weight: u32) -> Self {
        LinkSpec {
            a: a.into(),
            b: b.into(),
            weight: Some(weight),
            weight_ab: None,
            weight_ba: None,
        }
    }

    /// A link with a separate weight per direction.
    pub fn asymmetric(
        a: impl Into<String>,
        b: impl Into<String>,
        weight_ab: u32,
        weight_ba: u32,
    ) -> Self {
        LinkSpec {
            a: a.into(),
            b: b.into(),
            weight: None,
            weight_ab: Some(weight_ab),
            weight_ba: Some(weight_ba),
        }
    }

    /// `(a -> b, b -> a)` weights, or `None` if the fields do not form exactly one of the two
    /// accepted shapes.
    pub fn directed_weights(&self) -> Option<(u32, u32)> {
        match (self.weight, self.weight_ab, self.weight_ba) {
            (Some(w), None, None) => Some((w, w)),
            (None, Some(ab), Some(ba)) => Some((ab, ba)),
            _ => None,
        }
    }
}

/// An iBGP session. With `kind` `client`, `b` is a route-reflector client of `a`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSpec {
    /// First router (the reflector for a client session).
    pub a: String,
    /// Second router (the client for a client session).
    pub b: String,
    /// Peer or client.
    pub kind: SessionKind,
}

impl SessionSpec {
    /// A session of the given kind.
    pub fn new(a: impl Into<String>, b: impl Into<String>, kind: SessionKind) -> Self {
        SessionSpec {
            a: a.into(),
            b: b.into(),
            kind,
        }
    }
    /// A peer session between `a` and `b`.
    pub fn peer(a: impl Into<String>, b: impl Into<String>) -> Self {
        Self::new(a, b, SessionKind::Peer)
    }
    /// A session in which `client` is a route-reflector client of `reflector`.
    pub fn client(reflector: impl Into<String>, client: impl Into<String>) -> Self {
        Self::new(reflector, client, SessionKind::Client)
    }
}

/// An external route for `prefix` learned at `router`. Attributes default to `local_pref` 100,
/// `as_path_len` 0, `origin` 0, `med` 0, and are omitted from the output when they have the
/// default value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalSpec {
    /// Egress router.
    pub router: String,
    /// Prefix name.
    pub prefix: String,
    /// BGP local preference (higher is better).
    #[serde(
        default = "default_local_pref",
        skip_serializing_if = "is_default_local_pref"
    )]
    pub local_pref: u32,
    /// AS-path length (shorter is better).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub as_path_len: u32,
    /// Origin code (lower is better).
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub origin: u8,
    /// Multi-exit discriminator (lower is better).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub med: u32,
}

impl ExternalSpec {
    /// A route with default attributes.
    pub fn new(router: impl Into<String>, prefix: impl Into<String>) -> Self {
        ExternalSpec {
            router: router.into(),
            prefix: prefix.into(),
            local_pref: 100,
            as_path_len: 0,
            origin: 0,
            med: 0,
        }
    }
    /// Sets the local preference.
    pub fn local_pref(mut self, v: u32) -> Self {
        self.local_pref = v;
        self
    }
    /// Sets the AS-path length.
    pub fn as_path_len(mut self, v: u32) -> Self {
        self.as_path_len = v;
        self
    }
    /// Sets the origin code.
    pub fn origin(mut self, v: u8) -> Self {
        self.origin = v;
        self
    }
    /// Sets the MED.
    pub fn med(mut self, v: u32) -> Self {
        self.med = v;
        self
    }
    /// The attributes as an IR value.
    pub fn attrs(&self) -> crate::RouteAttrs {
        crate::RouteAttrs {
            local_pref: self.local_pref,
            as_path_len: self.as_path_len,
            origin: self.origin,
            med: self.med,
        }
    }
}

/// A named update: a bundle of deltas applied atomically.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateSpec {
    /// Update name.
    pub id: String,
    /// What the update changes.
    pub deltas: Vec<Delta>,
}

impl UpdateSpec {
    /// An update with these deltas.
    pub fn new(id: impl Into<String>, deltas: Vec<Delta>) -> Self {
        UpdateSpec {
            id: id.into(),
            deltas,
        }
    }
}

/// Body of `set_weight`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetWeight {
    /// One endpoint (the tail when `directed`).
    pub a: String,
    /// The other endpoint (the head when `directed`).
    pub b: String,
    /// New weight.
    pub weight: u32,
    /// Change only `a -> b`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub directed: bool,
}

/// Two routers naming a link or a session, in either orientation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouterPair {
    /// One router.
    pub a: String,
    /// The other router.
    pub b: String,
}

impl RouterPair {
    /// The pair of `a` and `b`.
    pub fn new(a: impl Into<String>, b: impl Into<String>) -> Self {
        RouterPair {
            a: a.into(),
            b: b.into(),
        }
    }
}

/// A router and a prefix naming an external route.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalKey {
    /// Egress router.
    pub router: String,
    /// Prefix name.
    pub prefix: String,
}

/// One change inside an update.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delta {
    /// Change a link's weight (both directions unless `directed`).
    SetWeight(SetWeight),
    /// Add a link that does not exist.
    AddLink(LinkSpec),
    /// Remove an existing link (both directions).
    RemoveLink(RouterPair),
    /// Add an iBGP session between two routers that have none.
    AddSession(SessionSpec),
    /// Remove the iBGP session between two routers.
    RemoveSession(RouterPair),
    /// Replace the iBGP session between `a` and `b` (in either orientation) by this one.
    SetSession(SessionSpec),
    /// Add an eBGP session, with its cable, between two routers that have none.
    AddEbgp(RouterPair),
    /// Remove the eBGP session between two routers, with its cable.
    RemoveEbgp(RouterPair),
    /// Add an external route.
    AddExternal(ExternalSpec),
    /// Remove an external route.
    RemoveExternal(ExternalKey),
    /// Change the attributes of an external route.
    SetExternal(ExternalSpec),
}

impl Delta {
    /// `set_weight` on both directions.
    pub fn set_weight(a: impl Into<String>, b: impl Into<String>, weight: u32) -> Self {
        Delta::SetWeight(SetWeight {
            a: a.into(),
            b: b.into(),
            weight,
            directed: false,
        })
    }
    /// `set_weight` on `a -> b` only.
    pub fn set_weight_directed(a: impl Into<String>, b: impl Into<String>, weight: u32) -> Self {
        Delta::SetWeight(SetWeight {
            a: a.into(),
            b: b.into(),
            weight,
            directed: true,
        })
    }
    /// `add_link` with the same weight in both directions.
    pub fn add_link(a: impl Into<String>, b: impl Into<String>, weight: u32) -> Self {
        Delta::AddLink(LinkSpec::new(a, b, weight))
    }
    /// `remove_link`.
    pub fn remove_link(a: impl Into<String>, b: impl Into<String>) -> Self {
        Delta::RemoveLink(RouterPair::new(a, b))
    }
    /// `add_session`.
    pub fn add_session(a: impl Into<String>, b: impl Into<String>, kind: SessionKind) -> Self {
        Delta::AddSession(SessionSpec::new(a, b, kind))
    }
    /// `remove_session`.
    pub fn remove_session(a: impl Into<String>, b: impl Into<String>) -> Self {
        Delta::RemoveSession(RouterPair::new(a, b))
    }
    /// `set_session`.
    pub fn set_session(a: impl Into<String>, b: impl Into<String>, kind: SessionKind) -> Self {
        Delta::SetSession(SessionSpec::new(a, b, kind))
    }
    /// `add_ebgp`.
    pub fn add_ebgp(a: impl Into<String>, b: impl Into<String>) -> Self {
        Delta::AddEbgp(RouterPair::new(a, b))
    }
    /// `remove_ebgp`.
    pub fn remove_ebgp(a: impl Into<String>, b: impl Into<String>) -> Self {
        Delta::RemoveEbgp(RouterPair::new(a, b))
    }
    /// `add_external`.
    pub fn add_external(route: ExternalSpec) -> Self {
        Delta::AddExternal(route)
    }
    /// `remove_external`.
    pub fn remove_external(router: impl Into<String>, prefix: impl Into<String>) -> Self {
        Delta::RemoveExternal(ExternalKey {
            router: router.into(),
            prefix: prefix.into(),
        })
    }
    /// `set_external`.
    pub fn set_external(route: ExternalSpec) -> Self {
        Delta::SetExternal(route)
    }
}

/// Destination of a property, used by the [`PropertySpec`] constructors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dst {
    /// An internal destination router (or [`WILDCARD`]).
    Router(String),
    /// An external prefix (or [`WILDCARD`]).
    Prefix(String),
}

impl Dst {
    /// A router destination.
    pub fn router(name: impl Into<String>) -> Self {
        Dst::Router(name.into())
    }
    /// A prefix destination.
    pub fn prefix(name: impl Into<String>) -> Self {
        Dst::Prefix(name.into())
    }
    fn split(self) -> (Option<String>, Option<String>) {
        match self {
            Dst::Router(r) => (Some(r), None),
            Dst::Prefix(p) => (None, Some(p)),
        }
    }
}

/// Body of `reachability`. Exactly one of `dst` and `prefix` must be given.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReachabilitySpec {
    /// Source router or `*`.
    pub src: String,
    /// Destination router or `*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dst: Option<String>,
    /// Destination prefix or `*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
}

/// Body of `waypoint`. Exactly one of `dst` and `prefix` must be given.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaypointSpec {
    /// Source router or `*`.
    pub src: String,
    /// Destination router or `*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dst: Option<String>,
    /// Destination prefix or `*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    /// Router every forwarding path must traverse.
    pub via: String,
}

/// Body of `multipath`. Exactly one of `dst` and `prefix` must be given.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultipathSpec {
    /// Source router or `*`.
    pub src: String,
    /// Destination router or `*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dst: Option<String>,
    /// Destination prefix or `*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    /// Minimum number of distinct forwarding paths.
    pub min_paths: u32,
}

/// A safety property, possibly with wildcards.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PropertySpec {
    /// The source can reach the destination.
    Reachability(ReachabilitySpec),
    /// Every forwarding path from the source to the destination traverses `via`.
    Waypoint(WaypointSpec),
    /// The source has at least `min_paths` forwarding paths to the destination.
    Multipath(MultipathSpec),
}

impl PropertySpec {
    /// `reachability` from `src` to `dst`.
    pub fn reachability(src: impl Into<String>, dst: Dst) -> Self {
        let (d, p) = dst.split();
        PropertySpec::Reachability(ReachabilitySpec {
            src: src.into(),
            dst: d,
            prefix: p,
        })
    }
    /// `waypoint` from `src` to `dst` through `via`.
    pub fn waypoint(src: impl Into<String>, dst: Dst, via: impl Into<String>) -> Self {
        let (d, p) = dst.split();
        PropertySpec::Waypoint(WaypointSpec {
            src: src.into(),
            dst: d,
            prefix: p,
            via: via.into(),
        })
    }
    /// `multipath` from `src` to `dst` with at least `min_paths` paths.
    pub fn multipath(src: impl Into<String>, dst: Dst, min_paths: u32) -> Self {
        let (d, p) = dst.split();
        PropertySpec::Multipath(MultipathSpec {
            src: src.into(),
            dst: d,
            prefix: p,
            min_paths,
        })
    }

    /// `(src, dst, prefix)` fields, whatever the kind.
    pub fn endpoints(&self) -> (&str, Option<&str>, Option<&str>) {
        match self {
            PropertySpec::Reachability(s) => (&s.src, s.dst.as_deref(), s.prefix.as_deref()),
            PropertySpec::Waypoint(s) => (&s.src, s.dst.as_deref(), s.prefix.as_deref()),
            PropertySpec::Multipath(s) => (&s.src, s.dst.as_deref(), s.prefix.as_deref()),
        }
    }
}
