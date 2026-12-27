//! The scenario generators: the paper's nine and `fm2mcrr-rehome` (design.md, section 11,
//! "Common construction", "Scenarios", "Properties").

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use cursor_model::spec::{
    Delta, Dst, ExternalSpec, LinkSpec, PropertySpec, SessionSpec, UpdateSpec,
};
use cursor_model::{SessionKind, Spec, MAX_WEIGHT};

use crate::error::{param, GenError};
use crate::graph::Adjacency;
use crate::rng::Rng;
use crate::topology::Topology;

/// Purposes of the independent random streams derived from [`Params::seed`]. Separate streams keep
/// the weights identical across all scenarios for one seed (the direction pairs rely on it) and
/// make the egress draw independent of how many weights were drawn.
const STREAM_WEIGHTS: u64 = 1;
const STREAM_EGRESSES: u64 = 2;
const STREAM_FLOWS: u64 = 3;
const STREAM_REHOME: u64 = 4;

/// One of the paper's nine evaluation scenarios, or `fm2mcrr-rehome`, which adds eBGP changes to
/// `fm2mcrr`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scenario {
    /// `fm2scrr`: full mesh to one route-reflector cluster.
    Fm2Scrr,
    /// `scrr2fm`: one route-reflector cluster to full mesh.
    Scrr2Fm,
    /// `fm2mcrr`: full mesh to several route-reflector clusters.
    Fm2Mcrr,
    /// `mcrr2fm`: several route-reflector clusters to full mesh.
    Mcrr2Fm,
    /// `fm2msrr`: as `fm2mcrr`, and cross-cluster link weights doubled.
    Fm2Msrr,
    /// `double-igp`: every link weight doubled, no BGP.
    DoubleIgp,
    /// `halve-igp`: every link weight halved, no BGP.
    HalveIgp,
    /// `acquisition`: two full-mesh networks merged into one route-reflector cluster.
    Acquisition,
    /// `split`: the reverse of `acquisition`.
    Split,
    /// `fm2mcrr-rehome`: as `fm2mcrr`, and the eBGP session of every egress router moves to a
    /// nearby router (brought up there, shut down at the old one).
    Fm2McrrRehome,
}

impl Scenario {
    /// All scenarios, in the order of design.md's table.
    pub const ALL: [Scenario; 10] = [
        Scenario::Fm2Scrr,
        Scenario::Scrr2Fm,
        Scenario::Fm2Mcrr,
        Scenario::Mcrr2Fm,
        Scenario::Fm2Msrr,
        Scenario::DoubleIgp,
        Scenario::HalveIgp,
        Scenario::Acquisition,
        Scenario::Split,
        Scenario::Fm2McrrRehome,
    ];

    /// The scenario's name as used on the command line.
    pub fn name(self) -> &'static str {
        match self {
            Scenario::Fm2Scrr => "fm2scrr",
            Scenario::Scrr2Fm => "scrr2fm",
            Scenario::Fm2Mcrr => "fm2mcrr",
            Scenario::Mcrr2Fm => "mcrr2fm",
            Scenario::Fm2Msrr => "fm2msrr",
            Scenario::DoubleIgp => "double-igp",
            Scenario::HalveIgp => "halve-igp",
            Scenario::Acquisition => "acquisition",
            Scenario::Split => "split",
            Scenario::Fm2McrrRehome => "fm2mcrr-rehome",
        }
    }

    /// `double-igp` and `halve-igp`: no sessions, no external routes, waypoint flows.
    pub fn is_igp(self) -> bool {
        matches!(self, Scenario::DoubleIgp | Scenario::HalveIgp)
    }

    /// Scenarios whose cluster layout has [`Params::clusters`] reflectors.
    pub fn is_multi_cluster(self) -> bool {
        matches!(
            self,
            Scenario::Fm2Mcrr | Scenario::Mcrr2Fm | Scenario::Fm2Msrr | Scenario::Fm2McrrRehome
        )
    }

    /// `fm2mcrr-rehome`: every egress router's eBGP session moves to [`Layout::new_edges`].
    pub fn is_rehome(self) -> bool {
        self == Scenario::Fm2McrrRehome
    }

    /// `acquisition` and `split`: two sides.
    pub fn is_two_sided(self) -> bool {
        matches!(self, Scenario::Acquisition | Scenario::Split)
    }

    /// Scenarios with `w-` updates, the ones [`Params::directed_updates`] applies to.
    pub fn has_weight_updates(self) -> bool {
        matches!(
            self,
            Scenario::Fm2Msrr | Scenario::DoubleIgp | Scenario::HalveIgp
        )
    }
}

impl fmt::Display for Scenario {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Scenario {
    type Err = GenError;
    fn from_str(s: &str) -> Result<Self, GenError> {
        Scenario::ALL
            .into_iter()
            .find(|sc| sc.name() == s)
            .ok_or_else(|| GenError::UnknownScenario(s.to_string()))
    }
}

/// Generator parameters (design.md, section 11). Every field has the default of the design.
///
/// Validation, done by [`layout`] and [`generate`]:
///
/// - `weight_max` in `1..=MAX_WEIGHT / 2`, so that a doubled weight is still a valid weight;
/// - `egresses`, when given, in `1..=n`, and only for the BGP scenarios;
/// - `clusters`, when given, in `1..=n - 1` (at least one router must be a client), and only for
///   `fm2mcrr`, `mcrr2fm`, `fm2msrr` and `fm2mcrr-rehome`; the single-cluster scenarios always
///   use one reflector;
/// - `flows` at least 1 for the IGP scenarios; ignored by the others;
/// - `shared_prefix` and `primary_prefix` only for `fm2scrr`, `scrr2fm`, `fm2mcrr`, `mcrr2fm`,
///   `fm2msrr` (not `fm2mcrr-rehome`, whose egress routers move); `primary_prefix` needs at
///   least two egress routers (the primary and the backup);
/// - `waypoints_only` only together with `primary_prefix`;
/// - `directed_updates` only for the scenarios with `w-` updates (`fm2msrr`, `double-igp`,
///   `halve-igp`).
///
/// A parameter set for a scenario that does not use it is an error rather than silently ignored,
/// so that a mistyped command line does not produce an instance other than the one intended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Params {
    /// Seed of all random choices (weights, egresses, flows).
    pub seed: u64,
    /// IGP weights are uniform in `1..=weight_max`. Default 100.
    pub weight_max: u32,
    /// Number of egress routers. Default `max(2, n / 10)`.
    pub egresses: Option<usize>,
    /// Number of route reflectors of the multi-cluster scenarios. Default `max(2, n / 20)`.
    pub clusters: Option<usize>,
    /// Number of waypoint flows of the IGP scenarios. Default 1: the stringent rules of different
    /// flows often contradict each other, so more flows make cyclic stringent rules much more
    /// likely. `cursor synth` then searches exactly on the A-B rules, which finds an order or
    /// shows that none exists; with enough flows some instances have no safe order at all.
    pub flows: usize,
    /// Every egress also announces the prefix `shared`.
    pub shared_prefix: bool,
    /// The first two egresses announce the prefix `primary`, the first one (the primary egress)
    /// with a higher local preference than the second (the backup egress), and waypoint
    /// properties ask that the primary egress stay selected.
    pub primary_prefix: bool,
    /// With `primary_prefix`: the instance asks only for the waypoint properties of `primary`
    /// and for no reachability property, so that nothing else constrains the order or covers
    /// the waypoint instances. Updates, sessions, announcements and the layout are unchanged.
    pub waypoints_only: bool,
    /// Weight changes are two directed updates per link instead of one.
    pub directed_updates: bool,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            seed: 0,
            weight_max: 100,
            egresses: None,
            clusters: None,
            flows: 1,
            shared_prefix: false,
            primary_prefix: false,
            waypoints_only: false,
            directed_updates: false,
        }
    }
}

/// The layout decisions of one instance, exposed so that tests and tools can show them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// Reflector router ids, ascending. One entry for the single-cluster scenarios (and the
    /// reflector of `acquisition` / `split`); empty for the IGP scenarios.
    pub reflectors: Vec<u32>,
    /// Per router: index into `reflectors` of its cluster (empty for the IGP scenarios).
    pub cluster_of: Vec<u32>,
    /// Egress router ids, ascending; empty for the IGP scenarios.
    pub egresses: Vec<u32>,
    /// The egress announcing `primary` with the higher local preference: the first egress, when
    /// `primary_prefix` is set.
    pub primary_egress: Option<u32>,
    /// The other egress announcing `primary`, with the lower local preference: the second
    /// egress, when `primary_prefix` is set.
    pub backup_egress: Option<u32>,
    /// `acquisition` and `split` only: 0 = side A, 1 = side B; otherwise empty.
    pub side_of: Vec<u8>,
    /// `fm2mcrr-rehome` only: per egress (same index as `egresses`), the router that takes over
    /// its eBGP session; otherwise empty.
    pub new_edges: Vec<u32>,
    /// Per topology edge, the base weight `w` of the scenario table.
    pub weights: Vec<u32>,
}

impl Layout {
    fn is_reflector(&self, r: u32) -> bool {
        self.reflectors.binary_search(&r).is_ok()
    }

    fn reflector_of(&self, r: u32) -> u32 {
        self.reflectors[self.cluster_of[r as usize] as usize]
    }

    /// The session between `a < b` in the cluster layout (design.md, "Cluster layout"): a peer
    /// session between two reflectors, a client session from a reflector to each router of its
    /// cluster, nothing else.
    fn cluster_session(&self, a: u32, b: u32) -> Option<RrSession> {
        match (self.is_reflector(a), self.is_reflector(b)) {
            (true, true) => Some(RrSession::Peer),
            (true, false) if self.reflector_of(b) == a => Some(RrSession::Client(a, b)),
            (false, true) if self.reflector_of(a) == b => Some(RrSession::Client(b, a)),
            _ => None,
        }
    }
}

#[derive(Copy, Clone)]
enum RrSession {
    Peer,
    /// `(reflector, client)`.
    Client(u32, u32),
}

fn validate(scenario: Scenario, topo: &Topology, p: &Params) -> Result<(), GenError> {
    topo.validate()?;
    let n = topo.num_routers();
    let sc = scenario.name();
    let unused = |name: &'static str, value: String| {
        Err(param(name, value, format!("does not apply to {sc}")))
    };
    if p.weight_max < 1 || p.weight_max > MAX_WEIGHT / 2 {
        return Err(param(
            "weight_max",
            p.weight_max,
            format!(
                "must be in 1..={} so that doubled weights stay valid",
                MAX_WEIGHT / 2
            ),
        ));
    }
    if let Some(k) = p.egresses {
        if scenario.is_igp() {
            return unused("egresses", k.to_string());
        }
        if k < 1 || k > n {
            return Err(param(
                "egresses",
                k,
                format!("must be in 1..={n} (the number of routers)"),
            ));
        }
    }
    if let Some(c) = p.clusters {
        if !scenario.is_multi_cluster() {
            return unused("clusters", c.to_string());
        }
        if c < 1 || c >= n {
            return Err(param(
                "clusters",
                c,
                format!(
                    "must be in 1..={} so that at least one of the {n} routers is a client",
                    n - 1
                ),
            ));
        }
    }
    if scenario.is_igp() && p.flows < 1 {
        return Err(param("flows", p.flows, "must be at least 1"));
    }
    let prefix_flags_apply =
        !scenario.is_igp() && !scenario.is_two_sided() && !scenario.is_rehome();
    if p.shared_prefix && !prefix_flags_apply {
        return unused("shared_prefix", "true".into());
    }
    if p.primary_prefix && !prefix_flags_apply {
        return unused("primary_prefix", "true".into());
    }
    if p.primary_prefix {
        // Mirrors the default of `layout` for these scenarios.
        let k = p.egresses.unwrap_or((n / 10).max(2).min(n));
        if k < 2 {
            return Err(param(
                "egresses",
                k,
                "primary_prefix needs at least 2 egress routers (a primary and a backup)",
            ));
        }
    }
    if p.waypoints_only && !p.primary_prefix {
        return Err(param(
            "waypoints_only",
            "true",
            "only applies with primary_prefix (--primary-prefix): it keeps the waypoint \
             properties of `primary` and drops every other property",
        ));
    }
    if p.directed_updates && !scenario.has_weight_updates() {
        return unused("directed_updates", "true".into());
    }
    Ok(())
}

/// The layout decisions for `scenario` on `topo` (design.md, section 11, "Common construction").
///
/// - Weights: one per edge, uniform in `1..=weight_max`, from a stream of the seed that no other
///   choice draws from, so all scenarios with the same seed share them.
/// - Reflectors: the routers of highest degree (lower id on ties), listed in ascending id.
///   Every router joins the cluster of its nearest reflector in hops, the lower id on ties.
/// - `acquisition` / `split`: the two routers of highest degree are the seeds; side A is every
///   router at most as far from the first seed as from the second. A shortest path from a router
///   to the seed of its side stays on that side, so both sides are connected by their own links.
///   The reflector is the first seed.
/// - Egresses: `egresses` (default `max(2, n / 10)`) routers by a partial shuffle, sorted. For
///   `acquisition` / `split` at least 2: one uniform router of side A, then one of side B, then
///   the rest by a partial shuffle of all remaining routers, so each side has an egress.
/// - `fm2mcrr-rehome`: the reflectors, clusters and egresses of `fm2mcrr` for the same seed, and
///   per egress a new edge router (see [`new_edges`]).
pub fn layout(scenario: Scenario, topo: &Topology, params: &Params) -> Result<Layout, GenError> {
    validate(scenario, topo, params)?;
    let n = topo.num_routers();
    let mut rng = Rng::derive(params.seed, STREAM_WEIGHTS);
    let weights: Vec<u32> = topo
        .edges
        .iter()
        .map(|_| rng.range(1, u64::from(params.weight_max)) as u32)
        .collect();
    let mut lay = Layout {
        reflectors: Vec::new(),
        cluster_of: Vec::new(),
        egresses: Vec::new(),
        primary_egress: None,
        backup_egress: None,
        side_of: Vec::new(),
        new_edges: Vec::new(),
        weights,
    };
    if scenario.is_igp() {
        return Ok(lay);
    }
    let adj = Adjacency::new(n, &topo.edges);
    let degrees = topo.degrees();
    let mut by_degree: Vec<u32> = (0..n as u32).collect();
    by_degree.sort_by_key(|&r| (Reverse(degrees[r as usize]), r));
    let mut rng = Rng::derive(params.seed, STREAM_EGRESSES);
    let default_k = (n / 10).max(2).min(n);
    if scenario.is_two_sided() {
        let (s1, s2) = (by_degree[0], by_degree[1]);
        let (d1, d2) = (adj.bfs(s1), adj.bfs(s2));
        lay.side_of = (0..n).map(|v| u8::from(d1[v] > d2[v])).collect();
        for (side, seed) in [(0u8, s1), (1, s2)] {
            let reach = adj.bfs_within(seed, |v| lay.side_of[v as usize] == side);
            if let Some(v) = (0..n).find(|&v| lay.side_of[v] == side && reach[v].is_none()) {
                // Unreachable by the argument in the doc comment; kept as a guard.
                return Err(GenError::InvalidTopology(format!(
                    "side {} of {scenario} is not connected: {} cannot reach {}",
                    if side == 0 { 'A' } else { 'B' },
                    topo.names[v],
                    topo.names[seed as usize]
                )));
            }
        }
        lay.reflectors = vec![s1];
        lay.cluster_of = vec![0; n];
        let k = params.egresses.unwrap_or(default_k).max(2);
        let side = |s: u8| -> Vec<u32> {
            (0..n as u32)
                .filter(|&v| lay.side_of[v as usize] == s)
                .collect()
        };
        let (a, b) = (side(0), side(1));
        let ea = a[rng.below(a.len() as u64) as usize];
        let eb = b[rng.below(b.len() as u64) as usize];
        let mut rest: Vec<u32> = (0..n as u32).filter(|&v| v != ea && v != eb).collect();
        rng.partial_shuffle(&mut rest, k - 2);
        lay.egresses = [ea, eb]
            .into_iter()
            .chain(rest[..k - 2].iter().copied())
            .collect();
    } else {
        let c = if scenario.is_multi_cluster() {
            params.clusters.unwrap_or((n / 20).max(2))
        } else {
            1
        };
        let mut reflectors = by_degree[..c].to_vec();
        reflectors.sort_unstable();
        lay.cluster_of = adj.nearest_source(&reflectors);
        lay.reflectors = reflectors;
        let k = params.egresses.unwrap_or(default_k);
        let mut all: Vec<u32> = (0..n as u32).collect();
        rng.partial_shuffle(&mut all, k);
        lay.egresses = all[..k].to_vec();
    }
    lay.egresses.sort_unstable();
    if scenario.is_rehome() {
        lay.new_edges = new_edges(&adj, &lay, params.seed);
    }
    if params.primary_prefix {
        // `validate` has made sure that there are two egresses.
        lay.primary_egress = Some(lay.egresses[0]);
        lay.backup_egress = Some(lay.egresses[1]);
    }
    Ok(lay)
}

/// The router that takes over the eBGP session of each egress in `fm2mcrr-rehome` (design.md,
/// section 11, "Scenarios"), in the order of `lay.egresses`.
///
/// For each egress `o`, in ascending id, the router other than `o` that is smallest by
/// `(tier, other cluster, hops from o)`:
///
/// - tier 0: not a reflector, not an egress, not yet chosen for another egress; tier 1: not a
///   reflector, not an egress (shared with an earlier egress); tier 2: not a reflector (another
///   egress); tier 3: any router;
/// - other cluster: 0 if the router is in `o`'s cluster (a circuit re-homed inside its PoP stays
///   in its region's cluster), else 1;
/// - hops: the BFS distance from `o`.
///
/// Ties are broken uniformly at random from a stream of the seed that nothing else draws from,
/// so that the rest of the layout is that of `fm2mcrr` for the same seed. On the topologies of
/// the evaluation the winner is always of tier 0 and in `o`'s cluster: an ordinary router,
/// usually a neighbour of `o`, that had no eBGP session before.
fn new_edges(adj: &Adjacency, lay: &Layout, seed: u64) -> Vec<u32> {
    let n = adj.len();
    let mut rng = Rng::derive(seed, STREAM_REHOME);
    let is_egress = |v: u32| lay.egresses.binary_search(&v).is_ok();
    let mut chosen = vec![false; n];
    let mut out = Vec::with_capacity(lay.egresses.len());
    for &o in &lay.egresses {
        let dist = adj.bfs(o);
        let tier = |v: u32| -> u8 {
            if lay.is_reflector(v) {
                3
            } else if is_egress(v) {
                2
            } else if chosen[v as usize] {
                1
            } else {
                0
            }
        };
        let other = |v: u32| u8::from(lay.cluster_of[v as usize] != lay.cluster_of[o as usize]);
        let key = |v: u32| (tier(v), other(v), dist[v as usize].unwrap_or(u32::MAX));
        // `n >= 2` and the topology is connected, so some router other than `o` exists.
        let best = (0..n as u32)
            .filter(|&v| v != o)
            .map(key)
            .min()
            .expect("a topology with at least two routers");
        let ties: Vec<u32> = (0..n as u32)
            .filter(|&v| v != o && key(v) == best)
            .collect();
        let v = ties[rng.below(ties.len() as u64) as usize];
        chosen[v as usize] = true;
        out.push(v);
    }
    out
}

/// The sources of the `primary_prefix` waypoint properties (design.md, section 11,
/// "Properties"): the routers that select the primary egress `p`'s route in both end
/// configurations under the BGP model of design.md, section 9. Ascending.
///
/// Only `p` (local preference 200) and the backup egress `b` (100) announce `primary`. In the
/// model, a route learned over eBGP or from a client (class 0) beats one learned from a peer or a
/// reflector (class 1) before local preference is compared.
///
/// - Full mesh: `p` and `b` each select their own route (class 0); every other router learns
///   both from peers (class 1) and takes `p`'s by local preference. So: every router but `b`.
/// - Cluster layout, a cluster counting its reflector `R`. `R`'s eBGP- and client-learned
///   routes contain `p`'s if `p` is in the cluster, `b`'s if `b` is. With `p` in the cluster,
///   `R` selects `p` (local preference decides among class 0, also when `R` is `b`). With `b`
///   but not `p`, `R` selects `b` (class 0 against `p`'s class 1). With neither, `R` learns
///   from the other reflectors, whose best eBGP or client routes are `p`'s or `b`'s, and selects
///   `p` by local preference. A client other than `p` and `b` has no class 0 route and selects
///   what its reflector reflects. `p` and `b` select their own route unless they are a
///   reflector, covered above.
///
/// Both together: every `x != b` whose cluster contains `p` or does not contain `b`. (`b` as a
/// reflector with `p` in its cluster selects `p` in the cluster layout, but its own route in the
/// full mesh, so it is excluded either way.)
pub fn primary_sources(lay: &Layout) -> Vec<u32> {
    let (Some(primary), Some(backup)) = (lay.primary_egress, lay.backup_egress) else {
        return Vec::new();
    };
    let primary_cluster = lay.cluster_of[primary as usize];
    let backup_cluster = lay.cluster_of[backup as usize];
    (0..lay.cluster_of.len() as u32)
        .filter(|&x| {
            let c = lay.cluster_of[x as usize];
            x != backup && (c == primary_cluster || c != backup_cluster)
        })
        .collect()
}

/// Builds the instance for `scenario` on `topo` (design.md, section 11). A pure function of its
/// arguments: equal arguments give equal specs and byte-identical JSON.
///
/// Layout of the output: links in topology edge order; sessions ordered by `(min, max)` router
/// id of their endpoints; external routes `p-<egress>` for each egress, then `shared`, then
/// `primary`; updates by kind in the order of the scenario table, inside a kind by the ids in
/// the name; properties: reachability (one entry per prefix with source `*`, or per source and
/// prefix for `acquisition` / `split`; none with `waypoints_only`), then waypoints.
///
/// For the IGP scenarios the waypoint flows are computed on the scenario's initial weights
/// (`w` for `double-igp`, `2w` for `halve-igp`, which have the same shortest paths). A pair
/// `(s, d)` drawn a second time is not evaluated again, so no flow is emitted twice.
pub fn generate(scenario: Scenario, topo: &Topology, params: &Params) -> Result<Spec, GenError> {
    let lay = layout(scenario, topo, params)?;
    let mut b = Builder {
        topo,
        lay: &lay,
        params,
        spec: Spec::new(topo.names.iter().cloned()),
        updates: Vec::new(),
    };
    match scenario {
        Scenario::Fm2Scrr | Scenario::Fm2Mcrr | Scenario::Fm2Msrr => {
            b.base_links(1, |_| true);
            b.fm_to_rr();
            if scenario == Scenario::Fm2Msrr {
                let cross: Vec<usize> = (0..topo.edges.len())
                    .filter(|&e| {
                        let (x, y) = topo.edges[e];
                        lay.cluster_of[x as usize] != lay.cluster_of[y as usize]
                    })
                    .collect();
                b.weight_updates(&cross, 2);
            }
            b.bgp_routes_and_properties();
        }
        Scenario::Scrr2Fm | Scenario::Mcrr2Fm => {
            b.base_links(1, |_| true);
            b.rr_to_fm();
            b.bgp_routes_and_properties();
        }
        Scenario::DoubleIgp | Scenario::HalveIgp => {
            let (init, target) = if scenario == Scenario::DoubleIgp {
                (1, 2)
            } else {
                (2, 1)
            };
            b.base_links(init, |_| true);
            let all: Vec<usize> = (0..topo.edges.len()).collect();
            b.weight_updates(&all, target);
            b.flows(scenario, init)?;
        }
        Scenario::Acquisition => b.acquisition(),
        Scenario::Split => b.split(),
        Scenario::Fm2McrrRehome => {
            b.base_links(1, |_| true);
            b.fm_to_rr();
            b.rehome();
            b.bgp_routes_and_properties();
        }
    }
    let mut spec = b.spec;
    spec.updates = b.updates.into_iter().flatten().collect();
    Ok(spec)
}

struct Builder<'a> {
    topo: &'a Topology,
    lay: &'a Layout,
    params: &'a Params,
    spec: Spec,
    /// One list per kind, each sorted by `(a, b)` before it is closed; concatenated at the end.
    updates: Vec<Vec<UpdateSpec>>,
}

impl Builder<'_> {
    fn name(&self, r: u32) -> &str {
        &self.topo.names[r as usize]
    }

    fn n(&self) -> u32 {
        self.topo.num_routers() as u32
    }

    fn same_side(&self, a: u32, b: u32) -> bool {
        self.lay.side_of[a as usize] == self.lay.side_of[b as usize]
    }

    /// Initial links: the edges for which `keep` holds, weight `factor * w`.
    fn base_links(&mut self, factor: u32, keep: impl Fn(usize) -> bool) {
        for (e, &(a, b)) in self.topo.edges.iter().enumerate() {
            if keep(e) {
                let link = LinkSpec::new(self.name(a), self.name(b), factor * self.lay.weights[e]);
                self.spec.links.push(link);
            }
        }
    }

    /// Appends one kind of updates; `items` are `((a, b), update)` and get sorted by `(a, b)`.
    fn push_kind(&mut self, mut items: Vec<((u32, u32), UpdateSpec)>) {
        items.sort_by_key(|(k, _)| *k);
        self.updates
            .push(items.into_iter().map(|(_, u)| u).collect());
    }

    fn update(&self, prefix: &str, a: u32, b: u32, delta: Delta) -> ((u32, u32), UpdateSpec) {
        let id = format!("{prefix}-{}-{}", self.name(a), self.name(b));
        ((a, b), UpdateSpec::new(id, vec![delta]))
    }

    fn peer(&self, a: u32, b: u32) -> SessionSpec {
        SessionSpec::peer(self.name(a), self.name(b))
    }

    fn client(&self, r: u32, c: u32) -> SessionSpec {
        SessionSpec::client(self.name(r), self.name(c))
    }

    /// `fm2scrr`, `fm2mcrr` and the session part of `fm2msrr`.
    fn fm_to_rr(&mut self) {
        let (mut rr, mut rm) = (Vec::new(), Vec::new());
        for a in 0..self.n() {
            for b in a + 1..self.n() {
                self.spec.ibgp.push(self.peer(a, b));
                match self.lay.cluster_session(a, b) {
                    Some(RrSession::Peer) => {}
                    Some(RrSession::Client(r, c)) => rr.push(self.update(
                        "rr",
                        r,
                        c,
                        Delta::set_session(self.name(r), self.name(c), SessionKind::Client),
                    )),
                    None => rm.push(self.update(
                        "rm",
                        a,
                        b,
                        Delta::remove_session(self.name(a), self.name(b)),
                    )),
                }
            }
        }
        self.push_kind(rr);
        self.push_kind(rm);
    }

    /// `scrr2fm` and `mcrr2fm`.
    fn rr_to_fm(&mut self) {
        let (mut add, mut peer) = (Vec::new(), Vec::new());
        for a in 0..self.n() {
            for b in a + 1..self.n() {
                let (na, nb) = (self.name(a).to_string(), self.name(b).to_string());
                match self.lay.cluster_session(a, b) {
                    Some(RrSession::Peer) => self.spec.ibgp.push(self.peer(a, b)),
                    Some(RrSession::Client(r, c)) => {
                        self.spec.ibgp.push(self.client(r, c));
                        let d = Delta::set_session(na, nb, SessionKind::Peer);
                        peer.push(self.update("peer", a, b, d));
                    }
                    None => {
                        let d = Delta::add_session(na, nb, SessionKind::Peer);
                        add.push(self.update("add", a, b, d));
                    }
                }
            }
        }
        self.push_kind(add);
        self.push_kind(peer);
    }

    /// `w-` updates for the given edges to `factor * w`.
    fn weight_updates(&mut self, edges: &[usize], factor: u32) {
        let mut items = Vec::new();
        for &e in edges {
            let (a, b) = self.topo.edges[e];
            let w = factor * self.lay.weights[e];
            let (na, nb) = (self.name(a), self.name(b));
            if self.params.directed_updates {
                items.push(self.update("w", a, b, Delta::set_weight_directed(na, nb, w)));
                items.push(self.update("w", b, a, Delta::set_weight_directed(nb, na, w)));
            } else {
                items.push(self.update("w", a, b, Delta::set_weight(na, nb, w)));
            }
        }
        self.push_kind(items);
    }

    /// `fm2mcrr-rehome`: for egress `o` and its new edge router `n`, `up-<n>-<o>` brings up at
    /// `n` the eBGP session that announces `p-<o>`, and `down-<o>-<n>` shuts it down at `o`.
    /// Both routes have the default attributes: the same neighbour, the same announcement.
    fn rehome(&mut self) {
        let (mut up, mut down) = (Vec::new(), Vec::new());
        for (&o, &n) in self.lay.egresses.iter().zip(&self.lay.new_edges) {
            let prefix = format!("p-{}", self.name(o));
            let d = Delta::add_external(ExternalSpec::new(self.name(n), &prefix));
            up.push(self.update("up", n, o, d));
            let d = Delta::remove_external(self.name(o), &prefix);
            down.push(self.update("down", o, n, d));
        }
        self.push_kind(up);
        self.push_kind(down);
    }

    /// External routes and properties of the BGP scenarios other than `acquisition` / `split`.
    fn bgp_routes_and_properties(&mut self) {
        let egress_names: Vec<String> = self
            .lay
            .egresses
            .iter()
            .map(|&e| self.name(e).to_string())
            .collect();
        let mut prefixes = Vec::new();
        for e in &egress_names {
            let p = format!("p-{e}");
            self.spec.external.push(ExternalSpec::new(e, &p));
            prefixes.push(p);
        }
        if self.params.shared_prefix {
            for e in &egress_names {
                self.spec.external.push(ExternalSpec::new(e, "shared"));
            }
            prefixes.push("shared".to_string());
        }
        if let (Some(primary), Some(backup)) = (self.lay.primary_egress, self.lay.backup_egress) {
            // Two announcers only: with every egress announcing, the violation of reachability
            // would be a product of one alternative per egress (exponentially many cubes), and
            // equal-preference backups would be chosen by IGP cost, which the option is not about.
            for (r, lp) in [(primary, 200), (backup, 100)] {
                let ext = ExternalSpec::new(self.name(r), "primary").local_pref(lp);
                self.spec.external.push(ext);
            }
            prefixes.push("primary".to_string());
        }
        if !self.params.waypoints_only {
            for p in prefixes {
                self.spec
                    .properties
                    .push(PropertySpec::reachability("*", Dst::prefix(p)));
            }
        }
        if let Some(primary) = self.lay.primary_egress {
            let via = self.name(primary).to_string();
            for x in primary_sources(self.lay) {
                self.spec.properties.push(PropertySpec::waypoint(
                    self.name(x),
                    Dst::prefix("primary"),
                    via.clone(),
                ));
            }
        }
    }

    /// External routes and properties of `acquisition` and `split`: reachability from every
    /// router to the prefixes of the egresses on its own side.
    fn two_sided_routes_and_properties(&mut self) {
        for &e in &self.lay.egresses {
            let ext = ExternalSpec::new(self.name(e), format!("p-{}", self.name(e)));
            self.spec.external.push(ext);
        }
        for x in 0..self.n() {
            for &e in &self.lay.egresses {
                if self.same_side(x, e) {
                    let p = Dst::prefix(format!("p-{}", self.name(e)));
                    let prop = PropertySpec::reachability(self.name(x), p);
                    self.spec.properties.push(prop);
                }
            }
        }
    }

    fn acquisition(&mut self) {
        let (topo, lay) = (self.topo, self.lay);
        let edges = &topo.edges;
        let r = lay.reflectors[0];
        let side = |v: u32| lay.side_of[v as usize];
        self.base_links(1, |e| side(edges[e].0) == side(edges[e].1));
        let (mut link, mut rr, mut rm) = (Vec::new(), Vec::new(), Vec::new());
        for (e, &(a, b)) in edges.iter().enumerate() {
            if !self.same_side(a, b) {
                let d = Delta::add_link(self.name(a), self.name(b), self.lay.weights[e]);
                link.push(self.update("link", a, b, d));
            }
        }
        for a in 0..self.n() {
            for b in a + 1..self.n() {
                if self.same_side(a, b) {
                    self.spec.ibgp.push(self.peer(a, b));
                    if a != r && b != r {
                        let d = Delta::remove_session(self.name(a), self.name(b));
                        rm.push(self.update("rm", a, b, d));
                    }
                }
            }
        }
        for x in (0..self.n()).filter(|&x| x != r) {
            let (nr, nx) = (self.name(r), self.name(x));
            let d = if self.same_side(r, x) {
                Delta::set_session(nr, nx, SessionKind::Client)
            } else {
                Delta::add_session(nr, nx, SessionKind::Client)
            };
            rr.push(self.update("rr", r, x, d));
        }
        self.push_kind(link);
        self.push_kind(rr);
        self.push_kind(rm);
        self.two_sided_routes_and_properties();
    }

    fn split(&mut self) {
        let r = self.lay.reflectors[0];
        self.base_links(1, |_| true);
        let (mut add, mut peer, mut rm, mut unlink) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for a in 0..self.n() {
            for b in a + 1..self.n() {
                let (na, nb) = (self.name(a).to_string(), self.name(b).to_string());
                if a == r || b == r {
                    let c = a + b - r;
                    self.spec.ibgp.push(self.client(r, c));
                    if self.same_side(r, c) {
                        let d = Delta::set_session(na, nb, SessionKind::Peer);
                        peer.push(self.update("peer", a, b, d));
                    } else {
                        rm.push(self.update("rm", a, b, Delta::remove_session(na, nb)));
                    }
                } else if self.same_side(a, b) {
                    let d = Delta::add_session(na, nb, SessionKind::Peer);
                    add.push(self.update("add", a, b, d));
                }
            }
        }
        for &(a, b) in &self.topo.edges {
            if !self.same_side(a, b) {
                let d = Delta::remove_link(self.name(a), self.name(b));
                unlink.push(self.update("unlink", a, b, d));
            }
        }
        self.push_kind(add);
        self.push_kind(peer);
        self.push_kind(rm);
        self.push_kind(unlink);
        self.two_sided_routes_and_properties();
    }

    /// Waypoint flows of the IGP scenarios, on the initial weights `factor * w`.
    fn flows(&mut self, scenario: Scenario, factor: u32) -> Result<(), GenError> {
        let n = u64::from(self.n());
        let weights: Vec<u32> = self.lay.weights.iter().map(|w| factor * w).collect();
        let adj = Adjacency::new(self.topo.num_routers(), &self.topo.edges);
        let mut rng = Rng::derive(self.params.seed, STREAM_FLOWS);
        let budget = self.params.flows.saturating_mul(100);
        let mut drawn = BTreeSet::new();
        let mut found = 0;
        for _ in 0..budget {
            if found == self.params.flows {
                break;
            }
            let s = rng.below(n) as u32;
            let mut d = rng.below(n - 1) as u32;
            if d >= s {
                d += 1;
            }
            if !drawn.insert((s, d)) {
                continue;
            }
            let chain = adj.shortest_path_dominators(s, d, &weights);
            // `chain` runs from d back to s; the routers strictly between are the candidates.
            if chain.len() < 3 {
                continue;
            }
            let inner = &chain[1..chain.len() - 1];
            let via = inner[rng.below(inner.len() as u64) as usize];
            self.spec.properties.push(PropertySpec::waypoint(
                self.name(s),
                Dst::router(self.name(d)),
                self.name(via),
            ));
            found += 1;
        }
        if found == 0 {
            return Err(GenError::NoFlows {
                scenario: scenario.name(),
                draws: budget,
            });
        }
        Ok(())
    }
}
