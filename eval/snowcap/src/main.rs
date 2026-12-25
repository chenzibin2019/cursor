//! Runs Snowcap (SIGCOMM'21) on an instance of `cursor gen`: the baseline of eval/fig11.py and
//! eval/rehome_snowcap.py.
//!
//!   snowcap-bridge synth INSTANCE [--time-limit SECONDS] [--order FILE] [--no-replay]
//!   snowcap-bridge check INSTANCE ORDER     replays an order of CURSOR (`cursor synth -o`)
//!
//! `synth` prints one tab-separated line: outcome, modifiers, conditions, synth_s, replay. synth_s
//! is `snowcap::synthesize` alone, as in Snowcap's own main program: the instance is read, and the
//! initial network converged, before the clock starts. `replay` says whether the returned order,
//! applied to a fresh copy of the network, keeps the policy after every modifier.
//!
//! How the instance maps to Snowcap:
//! - Each egress router gets one external neighbour, which advertises the router's prefixes over
//!   eBGP. A `local_pref` is an incoming route map there, the same before and after.
//! - An update that adds or removes an external route (the `up-` and `down-` updates of
//!   `fm2mcrr-rehome`) brings an eBGP session up or down: one modifier. Such a route has a neighbour
//!   of its own, with one link to its router, so that a router can take over several circuits one by
//!   one and no path inside the network leads through a neighbour. The link is always there; without
//!   the session it carries no route.
//! - Links are two directed weights in Snowcap, so an update that sets a link's weight becomes two
//!   modifiers. Every other update is one modifier.
//! - `reachability`: the source has a forwarding path to the prefix (`Condition::Reachable`).
//! - `waypoint`, for the egress reading (`--egress-waypoints` of CURSOR): the source has no path to
//!   the prefix that misses `via`. A source without a route does not violate a waypoint in CURSOR
//!   either. The policy is "not (one of the sources has such a path)", rather than "every source
//!   passes `via` or has no path": Snowcap goes through the conditions of all earlier states at
//!   every step, and this form has one condition per source instead of two and an `Or`.
//! - Prefixes that no property mentions are left out: they cannot change the answer, and Snowcap
//!   would spend time on them.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::process::exit;
use std::time::{Duration, Instant};

use serde::Deserialize;
use snowcap::hard_policies::{
    Condition, HardPolicy, LTLBoolean, LTLModal, LTLOperator, PathCondition,
};
use snowcap::netsim::config::{Config, ConfigExpr, ConfigModifier};
use snowcap::netsim::route_map::{RouteMapBuilder, RouteMapDirection};
use snowcap::netsim::{AsId, BgpSessionType, Network, Prefix, RouterId};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Instance {
    routers: Vec<String>,
    links: Vec<Link>,
    ibgp: Vec<Session>,
    external: Vec<External>,
    updates: Vec<Update>,
    properties: Vec<Property>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    a: String,
    b: String,
    weight: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Session {
    a: String,
    b: String,
    kind: Kind,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Peer,
    Client,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct External {
    router: String,
    prefix: String,
    local_pref: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    id: String,
    deltas: Vec<Delta>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Delta {
    SetSession(Session),
    RemoveSession { a: String, b: String },
    SetWeight(Link),
    AddExternal(External),
    RemoveExternal { router: String, prefix: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Property {
    Reachability {
        src: String,
        prefix: String,
    },
    Waypoint {
        src: String,
        prefix: String,
        via: String,
    },
}

fn die(msg: impl std::fmt::Display) -> ! {
    eprintln!("snowcap-bridge: {msg}");
    exit(2)
}

/// Links and sessions by their unordered pair of routers, so that an update finds its entry.
type Pair = (RouterId, RouterId);
fn pair(a: RouterId, b: RouterId) -> Pair {
    if a < b {
        (a, b)
    } else {
        (b, a)
    }
}

#[derive(Clone, Default)]
struct State {
    weights: BTreeMap<Pair, u32>,
    /// `Client`: the first router is the reflector, as in Snowcap and in `cursor gen`.
    sessions: BTreeMap<Pair, (RouterId, RouterId, Kind)>,
    /// The eBGP sessions that an update brings up or down: router and external neighbour.
    ebgp: BTreeSet<Pair>,
}

/// The external neighbour of each route that an update adds or removes, by router and prefix.
type Circuits = HashMap<(String, String), RouterId>;

fn circuit(circuits: &Circuits, router: &str, prefix: &str) -> RouterId {
    *circuits
        .get(&(router.to_string(), prefix.to_string()))
        .unwrap_or_else(|| die(format!("no circuit for {prefix} at {router}")))
}

struct Problem {
    net: Network,
    ids: HashMap<String, RouterId>,
    circuits: Circuits,
    initial: Config,
    target: Config,
    policy: HardPolicy,
    conditions: usize,
}

fn apply(state: &mut State, delta: &Delta, id: &dyn Fn(&str) -> RouterId, circuits: &Circuits) {
    match delta {
        Delta::SetSession(s) => {
            let (a, b) = (id(&s.a), id(&s.b));
            state.sessions.insert(pair(a, b), (a, b, s.kind));
        }
        Delta::RemoveSession { a, b } => {
            if state.sessions.remove(&pair(id(a), id(b))).is_none() {
                die(format!("no session {a}-{b} to remove"));
            }
        }
        Delta::SetWeight(l) => {
            if state
                .weights
                .insert(pair(id(&l.a), id(&l.b)), l.weight)
                .is_none()
            {
                die(format!("no link {}-{} to change", l.a, l.b));
            }
        }
        Delta::AddExternal(e) => {
            let at = (id(&e.router), circuit(circuits, &e.router, &e.prefix));
            if !state.ebgp.insert(at) {
                die(format!("{} at {} is already there", e.prefix, e.router));
            }
        }
        Delta::RemoveExternal { router, prefix } => {
            if !state
                .ebgp
                .remove(&(id(router), circuit(circuits, router, prefix)))
            {
                die(format!("no {prefix} at {router} to remove"));
            }
        }
    }
}

fn config(state: &State, fixed: &[ConfigExpr]) -> Config {
    let mut c = Config::new();
    let weights = state.weights.iter().flat_map(|(&(a, b), &w)| {
        let weight = w as f32;
        [
            ConfigExpr::IgpLinkWeight {
                source: a,
                target: b,
                weight,
            },
            ConfigExpr::IgpLinkWeight {
                source: b,
                target: a,
                weight,
            },
        ]
    });
    let sessions = state
        .sessions
        .values()
        .map(|&(source, target, kind)| ConfigExpr::BgpSession {
            source,
            target,
            session_type: match kind {
                Kind::Peer => BgpSessionType::IBgpPeer,
                Kind::Client => BgpSessionType::IBgpClient,
            },
        });
    let ebgp = state
        .ebgp
        .iter()
        .map(|&(source, target)| ConfigExpr::BgpSession {
            source,
            target,
            session_type: BgpSessionType::EBgp,
        });
    for e in weights
        .chain(sessions)
        .chain(ebgp)
        .chain(fixed.iter().cloned())
    {
        c.add(e)
            .unwrap_or_else(|e| die(format!("configuration: {e}")));
    }
    c
}

fn load(path: &str) -> (Instance, Problem) {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| die(format!("{path}: {e}")));
    let inst: Instance =
        serde_json::from_str(&text).unwrap_or_else(|e| die(format!("{path}: {e}")));

    let mut net = Network::new();
    let ids: HashMap<String, RouterId> = inst
        .routers
        .iter()
        .map(|r| (r.clone(), net.add_router(r.as_str())))
        .collect();
    let id = |r: &str| {
        *ids.get(r)
            .unwrap_or_else(|| die(format!("unknown router {r}")))
    };

    let mut state = State::default();
    for l in &inst.links {
        net.add_link(id(&l.a), id(&l.b));
        state.weights.insert(pair(id(&l.a), id(&l.b)), l.weight);
    }
    for s in &inst.ibgp {
        state
            .sessions
            .insert(pair(id(&s.a), id(&s.b)), (id(&s.a), id(&s.b), s.kind));
    }

    // Prefixes: only those of a property.
    let used: HashSet<&str> = inst
        .properties
        .iter()
        .map(|p| match p {
            Property::Reachability { prefix, .. } | Property::Waypoint { prefix, .. } => {
                prefix.as_str()
            }
        })
        .collect();
    let mut prefixes: HashMap<&str, Prefix> = HashMap::new();
    // Routes that an update adds or removes, with their router and prefix.
    let added = || {
        inst.updates
            .iter()
            .flat_map(|u| &u.deltas)
            .filter_map(|d| match d {
                Delta::AddExternal(e) => Some(e),
                _ => None,
            })
    };
    let moving: HashSet<(&str, &str)> = inst
        .updates
        .iter()
        .flat_map(|u| &u.deltas)
        .filter_map(|d| match d {
            Delta::AddExternal(e) => Some((e.router.as_str(), e.prefix.as_str())),
            Delta::RemoveExternal { router, prefix } => Some((router.as_str(), prefix.as_str())),
            _ => None,
        })
        .collect();
    if let Some((r, p)) = moving.iter().find(|(_, p)| !used.contains(p)) {
        die(format!(
            "an update moves {p} at {r}, which no property mentions"
        ));
    }
    let mut circuits = Circuits::new();
    // Per router, the neighbour of its routes that stay.
    let mut neighbours: BTreeMap<RouterId, RouterId> = BTreeMap::new();
    let mut fixed = Vec::new();
    let mut adverts = Vec::new();
    let initial_routes = inst.external.iter().map(|e| (e, true));
    for (e, at_start) in initial_routes
        .chain(added().map(|e| (e, false)))
        .filter(|(e, _)| used.contains(e.prefix.as_str()))
    {
        let r = id(&e.router);
        let next = Prefix(prefixes.len() as u32);
        let prefix = *prefixes.entry(&e.prefix).or_insert(next);
        let mut connect = |name: String, session: bool| {
            let ext = net.add_external_router(name, AsId(65_001 + r.index() as u32));
            net.add_link(r, ext);
            for (source, target) in [(r, ext), (ext, r)] {
                fixed.push(ConfigExpr::IgpLinkWeight {
                    source,
                    target,
                    weight: 1.0,
                });
            }
            if session {
                fixed.push(ConfigExpr::BgpSession {
                    source: r,
                    target: ext,
                    session_type: BgpSessionType::EBgp,
                });
            }
            ext
        };
        let ext = if moving.contains(&(e.router.as_str(), e.prefix.as_str())) {
            let ext = connect(format!("ext-{}-{}", e.router, e.prefix), false);
            let key = (e.router.clone(), e.prefix.clone());
            if circuits.insert(key, ext).is_some() {
                die(format!("{} comes to {} twice", e.prefix, e.router));
            }
            if at_start {
                state.ebgp.insert((r, ext));
            }
            ext
        } else {
            *neighbours
                .entry(r)
                .or_insert_with(|| connect(format!("ext-{}", e.router), true))
        };
        if let Some(lp) = e.local_pref {
            fixed.push(ConfigExpr::BgpRouteMap {
                router: r,
                direction: RouteMapDirection::Incoming,
                map: RouteMapBuilder::new()
                    .order(10 + prefix.0 as usize)
                    .allow()
                    .match_neighbor(ext)
                    .match_prefix(prefix)
                    .set_local_pref(lp)
                    .build(),
            });
        }
        // One AS hop, the same everywhere, so that AS paths never decide between two egresses.
        adverts.push((ext, prefix, vec![AsId(65_001 + r.index() as u32)]));
    }

    let initial = config(&state, &fixed);
    let mut target_state = state;
    for u in &inst.updates {
        for d in &u.deltas {
            apply(&mut target_state, d, &id, &circuits);
        }
    }
    let target = config(&target_state, &fixed);

    let route = |p: &str| {
        *prefixes
            .get(p)
            .unwrap_or_else(|| die(format!("no router advertises {p}")))
    };
    let sources = |src: &str| {
        if src == "*" {
            inst.routers.iter().map(|r| id(r)).collect()
        } else {
            vec![id(src)]
        }
    };
    let mut vars = Vec::new();
    let mut all: Vec<Box<dyn LTLOperator>> = Vec::new();
    let mut none: Vec<Box<dyn LTLOperator>> = Vec::new();
    for p in &inst.properties {
        match p {
            Property::Reachability { src, prefix } => {
                for r in sources(src) {
                    all.push(Box::new(vars.len()));
                    vars.push(Condition::Reachable(r, route(prefix), None));
                }
            }
            Property::Waypoint { src, prefix, via } => {
                for r in sources(src) {
                    none.push(Box::new(vars.len()));
                    let misses = PathCondition::Not(Box::new(PathCondition::Node(id(via))));
                    vars.push(Condition::Reachable(r, route(prefix), Some(misses)));
                }
            }
        }
    }
    let conditions = vars.len();
    let mut holds = LTLBoolean::And(all);
    if !none.is_empty() {
        let waypoints = LTLBoolean::Not(Box::new(LTLBoolean::Or(none)));
        holds = match holds {
            LTLBoolean::And(all) if all.is_empty() => waypoints,
            _ => LTLBoolean::And(vec![Box::new(holds), Box::new(waypoints)]),
        };
    }
    let policy = HardPolicy::new(vars, LTLModal::Globally(Box::new(holds)));

    net.set_config(&initial)
        .unwrap_or_else(|e| die(format!("initial configuration: {e}")));
    for (ext, prefix, as_path) in adverts {
        net.advertise_external_route(ext, prefix, as_path, None, None)
            .unwrap_or_else(|e| die(format!("initial routes: {e}")));
    }
    (
        inst,
        Problem {
            net,
            ids,
            circuits,
            initial,
            target,
            policy,
            conditions,
        },
    )
}

/// Whether the policy holds in the initial state and after every modifier of `order`, and whether
/// the order ends in the target configuration; else, the first step that fails.
///
/// Each state is checked on its own (the policy is `Globally`), so this needs no history.
fn replay(p: &Problem, order: &[ConfigModifier]) -> Result<(), String> {
    let mut net = p.net.clone();
    net.clear_undo_stack();
    let mut policy = p.policy.clone();
    let mut holds = |net: &mut Network| {
        let mut fw = net.get_forwarding_state();
        policy.reset();
        policy.step(net, &mut fw).map_err(|e| e.to_string())?;
        let ok = policy.check_overwrite_finish(true);
        if ok {
            Ok(())
        } else {
            Err(format!(
                "{:?}",
                policy
                    .last_errors_of_watch(&policy.get_watch_overwrite_finish(true))
                    .first()
            ))
        }
    };
    holds(&mut net).map_err(|e| format!("initial state: {e}"))?;
    for (i, m) in order.iter().enumerate() {
        net.apply_modifier(m)
            .map_err(|e| format!("step {}: {e}", i + 1))?;
        net.clear_undo_stack();
        holds(&mut net).map_err(|e| format!("step {} ({m:?}): {e}", i + 1))?;
    }
    if net
        .current_config()
        .get_diff(&p.target)
        .modifiers
        .is_empty()
    {
        Ok(())
    } else {
        Err("does not end in the target configuration".into())
    }
}

fn synth(path: &str, limit: Option<Duration>, out: Option<&str>, check: bool) {
    let (_, p) = load(path);
    let modifiers = p.initial.get_diff(&p.target).modifiers.len();

    let (net, a, b, policy) = (
        p.net.clone(),
        p.initial.clone(),
        p.target.clone(),
        p.policy.clone(),
    );
    let t = Instant::now();
    let result = snowcap::synthesize(net, a, b, policy, limit);
    let synth_s = t.elapsed().as_secs_f64();

    let (outcome, replayed) = match &result {
        Ok(order) if check => match replay(&p, order) {
            Ok(()) => ("order", "ok".to_string()),
            Err(e) => ("order", format!("FAILED: {e}")),
        },
        Ok(_) => ("order", "-".to_string()),
        Err(snowcap::Error::Timeout) => ("timeout", "-".to_string()),
        Err(e) => ("error", e.to_string()),
    };
    if let (Ok(order), Some(out)) = (&result, out) {
        let text: String = order.iter().map(|m| format!("{m:?}\n")).collect();
        std::fs::write(out, text).unwrap_or_else(|e| die(format!("{out}: {e}")));
    }
    println!(
        "{outcome}\t{modifiers}\t{}\t{synth_s:.6}\t{replayed}",
        p.conditions
    );
}

/// Replays an order of CURSOR. An update that is two modifiers (a link weight) is applied as one
/// step, as CURSOR means it.
fn check(path: &str, order_path: &str) {
    #[derive(Deserialize)]
    struct Order {
        sequence: Vec<String>,
    }
    let (inst, p) = load(path);
    let text =
        std::fs::read_to_string(order_path).unwrap_or_else(|e| die(format!("{order_path}: {e}")));
    let order: Order =
        serde_json::from_str(&text).unwrap_or_else(|e| die(format!("{order_path}: {e}")));
    let by_id: HashMap<&str, &Update> = inst.updates.iter().map(|u| (u.id.as_str(), u)).collect();
    if order.sequence.len() != inst.updates.len() {
        die(format!(
            "{} updates in the order, {} in the instance",
            order.sequence.len(),
            inst.updates.len()
        ));
    }
    let id = |r: &str| p.ids[r];
    let mut net = p.net.clone();
    let mut policy = p.policy.clone();
    let mut bad = 0usize;
    let mut first = String::new();
    for (i, u) in std::iter::once(None)
        .chain(order.sequence.iter().map(Some))
        .enumerate()
    {
        if let Some(u) = u {
            let current = net.current_config().clone();
            for d in &by_id[u.as_str()].deltas {
                for e in exprs(d, &id, &p.circuits) {
                    let m = modifier(&current, e);
                    net.apply_modifier(&m)
                        .unwrap_or_else(|e| die(format!("{u}: {e}")));
                }
            }
            net.clear_undo_stack();
        }
        let mut fw = net.get_forwarding_state();
        policy.reset();
        policy.step(&mut net, &mut fw).unwrap_or_else(|e| die(e));
        if !policy.check_overwrite_finish(true) {
            bad += 1;
            if first.is_empty() {
                let watch = policy.get_watch_overwrite_finish(true);
                first = format!(
                    "state {i} ({}): {:?}",
                    u.map_or("initial", |u| u),
                    policy.last_errors_of_watch(&watch).first()
                );
            }
        }
    }
    let end = net.current_config().get_diff(&p.target).modifiers.len();
    println!(
        "states {}\tviolating {bad}\tleft to the target {end}\t{first}",
        order.sequence.len() + 1
    );
    exit((bad > 0 || end > 0) as i32)
}

/// The expressions that a delta sets, or, with `None`, the session it removes.
fn exprs(
    d: &Delta,
    id: &dyn Fn(&str) -> RouterId,
    circuits: &Circuits,
) -> Vec<(Option<ConfigExpr>, Pair)> {
    match d {
        Delta::SetSession(s) => {
            let mut st = State::default();
            apply(&mut st, d, id, circuits);
            let e = config(&st, &[]).iter().next().cloned();
            vec![(e, (id(&s.a), id(&s.b)))]
        }
        Delta::RemoveSession { a, b } => vec![(None, (id(a), id(b)))],
        Delta::AddExternal(e) => {
            let (source, target) = (id(&e.router), circuit(circuits, &e.router, &e.prefix));
            let e = ConfigExpr::BgpSession {
                source,
                target,
                session_type: BgpSessionType::EBgp,
            };
            vec![(Some(e), (source, target))]
        }
        Delta::RemoveExternal { router, prefix } => {
            vec![(None, (id(router), circuit(circuits, router, prefix)))]
        }
        Delta::SetWeight(l) => [(id(&l.a), id(&l.b)), (id(&l.b), id(&l.a))]
            .map(|(source, target)| {
                (
                    Some(ConfigExpr::IgpLinkWeight {
                        source,
                        target,
                        weight: l.weight as f32,
                    }),
                    (source, target),
                )
            })
            .to_vec(),
    }
}

/// The modifier that makes `new` hold in `current`.
fn modifier(current: &Config, (new, at): (Option<ConfigExpr>, Pair)) -> ConfigModifier {
    let same_key = |e: &&ConfigExpr| match (e, &new) {
        (
            ConfigExpr::IgpLinkWeight { source, target, .. },
            Some(ConfigExpr::IgpLinkWeight { .. }),
        ) => (*source, *target) == at,
        (
            ConfigExpr::BgpSession { source, target, .. },
            None | Some(ConfigExpr::BgpSession { .. }),
        ) => pair(*source, *target) == pair(at.0, at.1),
        _ => false,
    };
    match (current.iter().find(same_key).cloned(), new) {
        (Some(from), Some(to)) => ConfigModifier::Update { from, to },
        (Some(from), None) => ConfigModifier::Remove(from),
        (None, Some(to)) => ConfigModifier::Insert(to),
        (None, None) => die("removes a session that is not there"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = || -> ! {
        die("usage: synth INSTANCE [--time-limit SECONDS] [--order FILE] [--no-replay] | check INSTANCE ORDER")
    };
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["check", inst, order] => check(inst, order),
        ["synth", inst, rest @ ..] => {
            let (mut limit, mut out, mut check) = (None, None, true);
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                match *a {
                    "--time-limit" => {
                        let s = it
                            .next()
                            .and_then(|v| v.parse().ok())
                            .unwrap_or_else(|| usage());
                        limit = Some(Duration::from_secs_f64(s));
                    }
                    "--order" => out = Some(*it.next().unwrap_or_else(|| usage())),
                    "--no-replay" => check = false,
                    _ => usage(),
                }
            }
            synth(inst, limit, out, check)
        }
        _ => usage(),
    }
}
