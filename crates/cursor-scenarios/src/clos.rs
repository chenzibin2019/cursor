//! `clos-refresh`: a hardware refresh of a three-tier Clos fabric under an ECMP redundancy
//! requirement (design.md, section 11, "The Clos refresh").
//!
//! The fabric has `planes` spine planes of `spines` spine switches each, and `pods` pods. A pod
//! has `tors` top-of-rack switches and one fabric switch per plane; every ToR is cabled to every
//! fabric switch of its pod, and the fabric switch of plane `p` to every spine of plane `p`.
//!
//! eBGP is the only routing protocol, set up as RFC 7938 describes it for data centers with a
//! Clos fabric:
//!
//! - **Sessions**: one single-hop eBGP session on every cable; no IGP and no iBGP.
//! - **AS numbers** (four-octet private ones, RFC 6996): one for all spines ([`SPINE_ASN`]), one
//!   per pod for its fabric switches ([`fabric_asn`]) and one per ToR ([`tor_asn`]).
//! - **Policy**: a ToR originates the prefix of its rack ([`rack_prefix`]) and nothing else is
//!   originated. Every switch announces its best route to all its neighbours, without a filter,
//!   and forwards over all shortest AS paths (ECMP). The AS numbers do the rest: a spine drops a
//!   route that has passed another spine, and a fabric switch one that has passed another fabric
//!   switch of its pod, so no route goes down and up again.
//!
//! Traffic between two racks is then spread over every path that goes up once and down once:
//! `planes * spines` paths between racks in different pods, `planes` inside a pod.
//!
//! The refresh replaces switches at two tiers:
//!
//! - **spines**: in each of the first `spine_planes` planes, the first `spine_swaps` spines are
//!   retired, each replaced by a new spine;
//! - **fabric switches**: in every `fabric_every`-th pod (pods 0, `fabric_every`, ...), the
//!   fabric switch of one of the other planes is replaced; the plane rotates from pod to pod.
//!
//! Every port of the old switches is in use, and the switch that stays at the other end of a
//! cable keeps its port count, so a new switch is wired by moving cables from the switch it
//! replaces, one port at a time. Each move is one update: it removes the session to the old
//! switch and adds the session to the new one on the same port. A new switch has the AS number of
//! the switch it replaces, so the neighbour that stays keeps its configuration. New switches
//! start without sessions and old switches end without sessions. With `free_ports` every move is
//! instead two updates, one adding the new session and one removing the old session, for fabrics
//! whose switches have spare ports.
//!
//! The properties ask every pair of racks to keep at least `min_paths` equal-cost paths when they
//! are in different pods, and `planes - 1` when they are in the same pod.

use std::fmt;

use cursor_model::spec::{AsnSpec, Delta, Dst, ExternalSpec, PropertySpec, RouterPair, UpdateSpec};
use cursor_model::Spec;

use crate::error::{param, GenError};

/// The scenario's name on the command line.
pub const CLOS_REFRESH: &str = "clos-refresh";

/// AS number of every spine, new ones included: the first four-octet number for private use
/// (4200000000 to 4294967294, RFC 6996).
pub const SPINE_ASN: u32 = 4_200_000_000;

/// AS number of the fabric switches of pod `q`, the new one included: 4210000012 in pod 12.
pub fn fabric_asn(q: usize) -> u32 {
    4_210_000_000 + q as u32
}

/// AS number of ToR `i` of pod `q`: 4220012003 for ToR 3 of pod 12.
pub fn tor_asn(q: usize, i: usize) -> u32 {
    4_220_000_000 + (ClosShape::MAX_TORS * q + i) as u32
}

/// The shape of the fabric, from the topology spec `clos:<pods>[:<planes>:<spines>:<tors>]`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ClosShape {
    /// Number of pods; at least 2, at most [`ClosShape::MAX_PODS`].
    pub pods: usize,
    /// Number of spine planes, which is also the number of fabric switches per pod; at least 2.
    /// Default 4.
    pub planes: usize,
    /// Spines per plane, which is also the number of uplinks of a fabric switch; at least 2.
    /// Default 4.
    pub spines: usize,
    /// ToRs per pod; at least 1, at most [`ClosShape::MAX_TORS`]. Default 4.
    pub tors: usize,
}

impl ClosShape {
    /// Default number of planes.
    pub const PLANES: usize = 4;
    /// Default number of spines per plane.
    pub const SPINES: usize = 4;
    /// Default number of ToRs per pod.
    pub const TORS: usize = 4;
    /// Most pods: [`tor_asn`] then stays inside the private range for every ToR.
    pub const MAX_PODS: usize = 74_967;
    /// Most ToRs per pod: their part of [`tor_asn`] has three digits.
    pub const MAX_TORS: usize = 1000;

    /// The default shape with `pods` pods.
    pub fn with_pods(pods: usize) -> ClosShape {
        ClosShape {
            pods,
            planes: Self::PLANES,
            spines: Self::SPINES,
            tors: Self::TORS,
        }
    }

    /// Parses `clos:<pods>` or `clos:<pods>:<planes>:<spines>:<tors>`.
    pub fn parse(spec: &str) -> Result<ClosShape, GenError> {
        let bad = |reason: String| GenError::TopologySpec {
            spec: spec.to_string(),
            reason,
        };
        let rest = spec.strip_prefix("clos:").ok_or_else(|| {
            bad("expected clos:<pods> or clos:<pods>:<planes>:<spines>:<tors>".to_string())
        })?;
        let parts: Vec<&str> = rest.split(':').collect();
        let num = |s: &str, what: &str| -> Result<usize, GenError> {
            s.parse::<u32>()
                .map(|v| v as usize)
                .map_err(|_| bad(format!("{what} {s:?} is not a non-negative 32-bit integer")))
        };
        let shape = match parts.as_slice() {
            [pods] => ClosShape::with_pods(num(pods, "pods")?),
            [pods, planes, spines, tors] => ClosShape {
                pods: num(pods, "pods")?,
                planes: num(planes, "planes")?,
                spines: num(spines, "spines")?,
                tors: num(tors, "tors")?,
            },
            _ => {
                return Err(bad(
                    "expected clos:<pods> or clos:<pods>:<planes>:<spines>:<tors>".to_string(),
                ))
            }
        };
        shape.validate().map_err(|e| match e {
            GenError::InvalidTopology(reason) => bad(reason),
            other => other,
        })?;
        Ok(shape)
    }

    fn validate(&self) -> Result<(), GenError> {
        let bad = |m: String| Err(GenError::InvalidTopology(m));
        if self.pods < 2 {
            return bad(format!("{} pods, at least 2 are needed", self.pods));
        }
        if self.planes < 2 {
            return bad(format!("{} planes, at least 2 are needed", self.planes));
        }
        if self.spines < 2 {
            return bad(format!(
                "{} spines per plane, at least 2 are needed",
                self.spines
            ));
        }
        if self.tors < 1 {
            return bad("0 ToRs per pod, at least 1 is needed".to_string());
        }
        if self.pods > Self::MAX_PODS {
            return bad(format!(
                "{} pods, the AS numbers are enough for {}",
                self.pods,
                Self::MAX_PODS
            ));
        }
        if self.tors > Self::MAX_TORS {
            return bad(format!(
                "{} ToRs per pod, the AS numbers are enough for {}",
                self.tors,
                Self::MAX_TORS
            ));
        }
        // Routers: ToRs, fabric switches and spines, and at most one new switch for each.
        let routers = self
            .pods
            .checked_mul(self.tors + self.planes)
            .and_then(|r| r.checked_add(self.planes * self.spines))
            .and_then(|r| r.checked_mul(2));
        if routers.is_none_or(|r| r > u32::MAX as usize) {
            return bad("the fabric does not fit 32-bit router ids".to_string());
        }
        Ok(())
    }

    /// ECMP paths between two ToRs in different pods in the unchanged fabric.
    pub fn inter_pod_paths(&self) -> usize {
        self.planes * self.spines
    }
}

impl fmt::Display for ClosShape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "clos:{}:{}:{}:{}",
            self.pods, self.planes, self.spines, self.tors
        )
    }
}

/// Parameters of `clos-refresh`. [`ClosParams::new`] gives the defaults for a shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosParams {
    /// The fabric.
    pub shape: ClosShape,
    /// Planes `0..spine_planes` have spines replaced. Default `planes / 2`.
    pub spine_planes: usize,
    /// Spines `0..spine_swaps` of each of those planes are replaced; at most `spines - 1`, so
    /// that every plane keeps a spine of the old generation. Default 1.
    pub spine_swaps: usize,
    /// Pods `0, fabric_every, 2 * fabric_every, ...` have one fabric switch replaced, in a plane
    /// without spine replacements (rotating over planes `spine_planes..planes`); 0 for none.
    /// Default 4.
    pub fabric_every: usize,
    /// Equal-cost paths that every pair of racks in different pods keeps. Default
    /// `planes * spines - ceil(spines / 2)`: a fabric switch swap needs that much slack (see
    /// design.md). Racks in the same pod keep `planes - 1`.
    pub min_paths: usize,
    /// Every cable move becomes two updates (add the new session; remove the old one).
    pub free_ports: bool,
}

impl ClosParams {
    /// The defaults for `shape`.
    pub fn new(shape: ClosShape) -> ClosParams {
        ClosParams {
            shape,
            spine_planes: shape.planes / 2,
            spine_swaps: 1,
            fabric_every: 4,
            min_paths: shape.inter_pod_paths() - shape.spines.div_ceil(2),
            free_ports: false,
        }
    }

    fn validate(&self) -> Result<(), GenError> {
        let s = &self.shape;
        s.validate()?;
        if self.spine_planes > s.planes {
            return Err(param(
                "spine_planes",
                self.spine_planes,
                format!("must be at most the number of planes, {}", s.planes),
            ));
        }
        if self.spine_swaps >= s.spines {
            return Err(param(
                "spine_swaps",
                self.spine_swaps,
                format!(
                    "must be below the number of spines per plane, {}, so that every plane keeps \
                     a spine of the old generation",
                    s.spines
                ),
            ));
        }
        if self.fabric_every > 0 && self.spine_planes == s.planes {
            return Err(param(
                "fabric_every",
                self.fabric_every,
                "fabric switches are replaced only in planes without spine replacements, and \
                 spine_planes covers every plane",
            ));
        }
        let max = s.inter_pod_paths();
        if self.min_paths < 1 || self.min_paths > max {
            return Err(param(
                "min_paths",
                self.min_paths,
                format!("must be in 1..={max} (the paths between two pods)"),
            ));
        }
        let lay = ClosLayout::new(self);
        if lay.spine_swaps() == 0 && lay.fabric_swaps.is_empty() {
            return Err(param(
                "spine_swaps",
                self.spine_swaps,
                "with these parameters nothing is replaced, so the instance has no update",
            ));
        }
        Ok(())
    }
}

/// Where the refresh replaces switches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosLayout {
    /// Planes with spine replacements: `0..spine_planes`.
    pub spine_planes: usize,
    /// Spines replaced in each of those planes: `0..spine_swaps`.
    pub spine_swaps_per_plane: usize,
    /// `(pod, plane)` of every fabric switch that is replaced, ascending by pod.
    pub fabric_swaps: Vec<(usize, usize)>,
}

impl ClosLayout {
    /// The layout of `params` (not validated).
    pub fn new(params: &ClosParams) -> ClosLayout {
        let s = &params.shape;
        let mut fabric_swaps = Vec::new();
        let free_planes = s.planes - params.spine_planes.min(s.planes);
        if params.fabric_every > 0 && free_planes > 0 {
            for (k, q) in (0..s.pods).step_by(params.fabric_every).enumerate() {
                fabric_swaps.push((q, params.spine_planes + k % free_planes));
            }
        }
        ClosLayout {
            spine_planes: params.spine_planes,
            spine_swaps_per_plane: params.spine_swaps,
            fabric_swaps,
        }
    }

    /// Number of spines replaced.
    pub fn spine_swaps(&self) -> usize {
        self.spine_planes * self.spine_swaps_per_plane
    }

    /// The plane whose fabric switch is replaced in pod `q`, if any.
    pub fn fabric_swap_plane(&self, q: usize) -> Option<usize> {
        self.fabric_swaps
            .binary_search_by_key(&q, |&(pod, _)| pod)
            .ok()
            .map(|i| self.fabric_swaps[i].1)
    }
}

/// ToR `i` of pod `q`.
pub fn tor_name(q: usize, i: usize) -> String {
    format!("t{q}.{i}")
}

/// Fabric switch of plane `p` in pod `q`.
pub fn fabric_name(q: usize, p: usize) -> String {
    format!("f{q}.{p}")
}

/// The new fabric switch that replaces [`fabric_name`]`(q, p)`.
pub fn new_fabric_name(q: usize, p: usize) -> String {
    format!("nf{q}.{p}")
}

/// Spine `j` of plane `p`.
pub fn spine_name(p: usize, j: usize) -> String {
    format!("s{p}.{j}")
}

/// The new spine that replaces [`spine_name`]`(p, j)`.
pub fn new_spine_name(p: usize, j: usize) -> String {
    format!("ns{p}.{j}")
}

/// The prefix of the servers below ToR `i` of pod `q`.
pub fn rack_prefix(q: usize, i: usize) -> String {
    format!("rack{q}.{i}")
}

/// Builds the `clos-refresh` instance. A pure function of its argument.
///
/// Routers, in this order: per pod its ToRs, its fabric switches and the new fabric switch if it
/// has one; then per plane its spines and its new spines. eBGP sessions, one per cable: per pod,
/// ToR to fabric switch (by ToR, then plane), then fabric switch to spine (by plane, then spine).
/// External routes: every ToR its rack's prefix, in router order. Updates (names `<kind>-<switch
/// that keeps the port>-<new switch>`):
///
/// - `up-f<q>.<p>-ns<p>.<j>`: fabric switch `f<q>.<p>` moves its uplink from spine `s<p>.<j>`
///   to the new spine `ns<p>.<j>`; by plane, spine, pod;
/// - per pod with a fabric swap in plane `p`: `dn-s<p>.<j>-nf<q>.<p>`, spine `s<p>.<j>` moves
///   its downlink to pod `q` from `f<q>.<p>` to the new `nf<q>.<p>` (by spine); then
///   `tor-t<q>.<i>-nf<q>.<p>`, ToR `t<q>.<i>` moves its plane-`p` uplink (by ToR).
///
/// With `free_ports`, each of these is an `add-<keeper>-<new>` update followed by an
/// `rm-<keeper>-<old>` update. Properties: `multipath` for every pair of ToRs, in router order,
/// from the first one to the rack of the second. The way back needs none of its own: it has the
/// same paths, reversed.
pub fn generate_clos(params: &ClosParams) -> Result<Spec, GenError> {
    params.validate()?;
    let s = params.shape;
    let lay = ClosLayout::new(params);
    let mut asns = Vec::new();
    for q in 0..s.pods {
        asns.extend((0..s.tors).map(|i| AsnSpec::new(tor_name(q, i), tor_asn(q, i))));
        asns.extend((0..s.planes).map(|p| AsnSpec::new(fabric_name(q, p), fabric_asn(q))));
        if let Some(p) = lay.fabric_swap_plane(q) {
            asns.push(AsnSpec::new(new_fabric_name(q, p), fabric_asn(q)));
        }
    }
    for p in 0..s.planes {
        asns.extend((0..s.spines).map(|j| AsnSpec::new(spine_name(p, j), SPINE_ASN)));
        if p < lay.spine_planes {
            let new = (0..lay.spine_swaps_per_plane).map(|j| new_spine_name(p, j));
            asns.extend(new.map(|name| AsnSpec::new(name, SPINE_ASN)));
        }
    }
    let mut spec = Spec::new(asns.iter().map(|a| a.router.clone()));
    spec.asns = asns;
    for q in 0..s.pods {
        for i in 0..s.tors {
            let uplinks = (0..s.planes).map(|p| RouterPair::new(tor_name(q, i), fabric_name(q, p)));
            spec.ebgp.extend(uplinks);
            let rack = ExternalSpec::new(tor_name(q, i), rack_prefix(q, i));
            spec.external.push(rack);
        }
        for p in 0..s.planes {
            let uplinks =
                (0..s.spines).map(|j| RouterPair::new(fabric_name(q, p), spine_name(p, j)));
            spec.ebgp.extend(uplinks);
        }
    }

    // One cable move: `keeper` keeps its port; its session to `old` is replaced by one to `new`.
    let mut updates = Vec::new();
    let mut cable = |kind: &str, keeper: String, old: String, new: String| {
        if params.free_ports {
            let add = Delta::add_ebgp(keeper.clone(), new.clone());
            updates.push(UpdateSpec::new(format!("add-{keeper}-{new}"), vec![add]));
            let rm = Delta::remove_ebgp(keeper.clone(), old.clone());
            updates.push(UpdateSpec::new(format!("rm-{keeper}-{old}"), vec![rm]));
        } else {
            let deltas = vec![
                Delta::remove_ebgp(keeper.clone(), old),
                Delta::add_ebgp(keeper.clone(), new.clone()),
            ];
            updates.push(UpdateSpec::new(format!("{kind}-{keeper}-{new}"), deltas));
        }
    };
    for p in 0..lay.spine_planes {
        for j in 0..lay.spine_swaps_per_plane {
            for q in 0..s.pods {
                cable(
                    "up",
                    fabric_name(q, p),
                    spine_name(p, j),
                    new_spine_name(p, j),
                );
            }
        }
    }
    for &(q, p) in &lay.fabric_swaps {
        for j in 0..s.spines {
            cable(
                "dn",
                spine_name(p, j),
                fabric_name(q, p),
                new_fabric_name(q, p),
            );
        }
        for i in 0..s.tors {
            cable(
                "tor",
                tor_name(q, i),
                fabric_name(q, p),
                new_fabric_name(q, p),
            );
        }
    }
    spec.updates = updates;

    let intra = (s.planes - 1) as u32;
    let inter = params.min_paths as u32;
    let tors: Vec<(usize, usize)> = (0..s.pods)
        .flat_map(|q| (0..s.tors).map(move |i| (q, i)))
        .collect();
    for (x, &(qa, ia)) in tors.iter().enumerate() {
        for &(qb, ib) in &tors[x + 1..] {
            let k = if qa == qb { intra } else { inter };
            spec.properties.push(PropertySpec::multipath(
                tor_name(qa, ia),
                Dst::prefix(rack_prefix(qb, ib)),
                k,
            ));
        }
    }
    Ok(spec)
}
