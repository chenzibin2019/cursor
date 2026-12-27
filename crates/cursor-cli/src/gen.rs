//! `cursor gen`: one evaluation instance as JSON (design.md, sections 11 and 12).

use std::path::PathBuf;

use clap::Args;
use cursor_scenarios::{
    generate, generate_clos, layout, topology, ClosLayout, ClosParams, ClosShape, Params, Scenario,
    CLOS_REFRESH,
};

use crate::{io, Failure};

const SCENARIOS: &str = "\
Scenarios (BGP ones ask for reachability from every router to every egress prefix):
  fm2scrr      full iBGP mesh to one route-reflector cluster
  scrr2fm      one route-reflector cluster to full iBGP mesh
  fm2mcrr      full iBGP mesh to several route-reflector clusters (--clusters)
  mcrr2fm      several route-reflector clusters to full iBGP mesh (--clusters)
  fm2msrr      as fm2mcrr, and the IGP weight of every cross-cluster link doubled
  double-igp   IGP only: every link weight doubled; waypoint properties (--flows)
  halve-igp    IGP only: every link weight halved; waypoint properties (--flows)
  acquisition  two full-mesh networks linked and merged into one route-reflector cluster
  split        the reverse of acquisition: one cluster split into two full-mesh networks
  fm2mcrr-rehome  as fm2mcrr, and the eBGP session of every egress router moves to a
               router of its cluster: brought up there (up-<new>-<old>), shut down at the
               old one (down-<old>-<new>); not with --shared-prefix or --primary-prefix
  clos-refresh hardware refresh of a Clos fabric (--topology clos:...) that routes with eBGP
               only (RFC 7938: one AS for the spines, one per pod for its fabric switches, one
               per ToR): old spines and fabric switches are replaced by new ones, one cable
               move per update, while every pair of racks keeps --min-paths equal-cost paths
               (racks in one pod: planes - 1)

Topologies (--topology):
  abilene         the 11-router, 14-link Abilene backbone
  ring:<n>        a ring of n >= 3 routers
  grid:<w>x<h>    a w by h grid
  ba:<n>:<m>      Barabasi-Albert: a clique on m + 1 routers, then each new router attaches
                  to m existing ones chosen by degree; n routers in total; uses --seed
  gml:<path>      a Topology Zoo GML file (largest connected component)
  clos:<pods>[:<planes>:<spines>:<tors>]
                  only for clos-refresh: a Clos fabric with <pods> pods, each with <tors> ToRs
                  and one fabric switch per plane, and <planes> spine planes of <spines> spines
                  (defaults 4, 4, 4)

The instance goes to standard output (or -o FILE); a one-line summary goes to standard error.
Exit codes: 0 success, 1 failure (unknown scenario or topology, invalid parameter, unwritable
output), 2 usage error.";

/// Generate an evaluation instance (a JSON network model) for one of the paper's scenarios.
#[derive(Args, Debug)]
#[command(after_help = SCENARIOS)]
pub struct GenArgs {
    /// Scenario: fm2scrr, scrr2fm, fm2mcrr, mcrr2fm, fm2msrr, double-igp, halve-igp,
    /// acquisition, split, fm2mcrr-rehome or clos-refresh (described below).
    pub scenario: String,
    /// Topology spec: abilene, ring:<n>, grid:<w>x<h>, ba:<n>:<m>, gml:<path>; clos:<pods>[...]
    /// for clos-refresh.
    #[arg(long, value_name = "SPEC")]
    pub topology: String,
    /// Seed of every random choice (link weights, egress routers, waypoint flows, ba topology).
    #[arg(long, value_name = "N", default_value_t = Params::default().seed)]
    pub seed: u64,
    /// Initial link weights are drawn uniformly from 1..=W.
    #[arg(long, value_name = "W", default_value_t = Params::default().weight_max)]
    pub weight_max: u32,
    /// Number of egress routers announcing prefixes (BGP scenarios; default max(2, n/10)).
    #[arg(long, value_name = "K")]
    pub egresses: Option<usize>,
    /// Number of route reflectors (fm2mcrr, mcrr2fm, fm2msrr, fm2mcrr-rehome; default
    /// max(2, n/20)).
    #[arg(long, value_name = "C")]
    pub clusters: Option<usize>,
    /// Number of waypoint properties to draw (double-igp, halve-igp).
    #[arg(long, value_name = "F", default_value_t = Params::default().flows)]
    pub flows: usize,
    /// Every egress also announces the prefix `shared` (single- and multi-cluster scenarios).
    #[arg(long)]
    pub shared_prefix: bool,
    /// The first egress (local preference 200) and the second (100) also announce `primary`,
    /// and waypoint properties require routers to keep using the first; needs 2 egresses.
    #[arg(long)]
    pub primary_prefix: bool,
    /// With --primary-prefix: ask only for the waypoint properties of `primary`, no
    /// reachability property; updates, sessions and announcements are unchanged.
    #[arg(long)]
    pub waypoints_only: bool,
    /// Weight changes are two directed updates per link instead of one.
    #[arg(long)]
    pub directed_updates: bool,
    /// clos-refresh: planes 0..K have spines replaced (default planes / 2).
    #[arg(long, value_name = "K")]
    pub spine_planes: Option<usize>,
    /// clos-refresh: spines replaced in each of those planes (default 1).
    #[arg(long, value_name = "R")]
    pub spine_swaps: Option<usize>,
    /// clos-refresh: every M-th pod has a fabric switch replaced, in a plane without spine
    /// replacements; 0 for none (default 4).
    #[arg(long, value_name = "M")]
    pub fabric_every: Option<usize>,
    /// clos-refresh: equal-cost paths that every pair of racks in different pods keeps
    /// (default planes * spines - ceil(spines / 2)).
    #[arg(long, value_name = "K")]
    pub min_paths: Option<usize>,
    /// clos-refresh: switches have spare ports, so every cable move becomes two updates (add
    /// the new session, remove the old one).
    #[arg(long)]
    pub free_ports: bool,
    /// Indented JSON instead of compact.
    #[arg(long)]
    pub pretty: bool,
    /// Write the instance to FILE instead of standard output.
    #[arg(short = 'o', long = "output", value_name = "FILE")]
    pub output: Option<PathBuf>,
}

/// At most this many names are listed for reflectors and egresses in the summary line; large
/// topologies would otherwise flood the terminal.
const MAX_LISTED: usize = 8;

fn list(names: &[&str]) -> String {
    if names.is_empty() {
        return String::new();
    }
    let mut s = names[..names.len().min(MAX_LISTED)].join(", ");
    if names.len() > MAX_LISTED {
        s.push_str(", ...");
    }
    format!(" ({s})")
}

/// The flags of the nine paper scenarios that are set, by their command-line names.
fn paper_flags_set(args: &GenArgs) -> Vec<&'static str> {
    let d = Params::default();
    let mut set = Vec::new();
    if args.weight_max != d.weight_max {
        set.push("--weight-max");
    }
    if args.egresses.is_some() {
        set.push("--egresses");
    }
    if args.clusters.is_some() {
        set.push("--clusters");
    }
    if args.flows != d.flows {
        set.push("--flows");
    }
    for (on, name) in [
        (args.shared_prefix, "--shared-prefix"),
        (args.primary_prefix, "--primary-prefix"),
        (args.waypoints_only, "--waypoints-only"),
        (args.directed_updates, "--directed-updates"),
    ] {
        if on {
            set.push(name);
        }
    }
    set
}

/// The flags of clos-refresh that are set.
fn clos_flags_set(args: &GenArgs) -> Vec<&'static str> {
    let mut set = Vec::new();
    for (on, name) in [
        (args.spine_planes.is_some(), "--spine-planes"),
        (args.spine_swaps.is_some(), "--spine-swaps"),
        (args.fabric_every.is_some(), "--fabric-every"),
        (args.min_paths.is_some(), "--min-paths"),
        (args.free_ports, "--free-ports"),
    ] {
        if on {
            set.push(name);
        }
    }
    set
}

/// Runs `cursor gen clos-refresh`.
fn run_clos(args: &GenArgs) -> Result<(), Failure> {
    let unused = paper_flags_set(args);
    if !unused.is_empty() {
        return Err(Failure::other(format!(
            "{} {} not apply to {CLOS_REFRESH}",
            unused.join(", "),
            if unused.len() == 1 { "does" } else { "do" }
        )));
    }
    let shape = ClosShape::parse(&args.topology).map_err(|e| Failure::other(e.to_string()))?;
    let mut params = ClosParams::new(shape);
    if let Some(k) = args.spine_planes {
        params.spine_planes = k;
    }
    if let Some(r) = args.spine_swaps {
        params.spine_swaps = r;
    }
    if let Some(m) = args.fabric_every {
        params.fabric_every = m;
    }
    if let Some(k) = args.min_paths {
        params.min_paths = k;
    }
    params.free_ports = args.free_ports;
    let spec = generate_clos(&params).map_err(|e| Failure::other(e.to_string()))?;
    let lay = ClosLayout::new(&params);
    let mut json = if args.pretty {
        spec.to_json_pretty()
    } else {
        spec.to_json()
    };
    json.push('\n');
    io::write_output(args.output.as_deref(), json.as_bytes())?;
    eprintln!(
        "{CLOS_REFRESH} on {shape}: {} routers, {} eBGP sessions, {} updates, {} property entries, \
         {} spines replaced (planes 0..{}), {} fabric switches replaced, at least {} of {} \
         paths between pods{}",
        spec.routers.len(),
        spec.ebgp.len(),
        spec.updates.len(),
        spec.properties.len(),
        lay.spine_swaps(),
        lay.spine_planes,
        lay.fabric_swaps.len(),
        params.min_paths,
        shape.inter_pod_paths(),
        if params.free_ports {
            ", free ports"
        } else {
            ""
        },
    );
    Ok(())
}

/// Runs `cursor gen`.
pub fn run(args: &GenArgs) -> Result<(), Failure> {
    if args.scenario == CLOS_REFRESH {
        return run_clos(args);
    }
    let unused = clos_flags_set(args);
    if !unused.is_empty() {
        return Err(Failure::other(format!(
            "{} only {} to {CLOS_REFRESH}",
            unused.join(", "),
            if unused.len() == 1 {
                "applies"
            } else {
                "apply"
            }
        )));
    }
    let scenario: Scenario = args
        .scenario
        .parse()
        .map_err(|e| Failure::other(format!("{e}")))?;
    let params = Params {
        seed: args.seed,
        weight_max: args.weight_max,
        egresses: args.egresses,
        clusters: args.clusters,
        flows: args.flows,
        shared_prefix: args.shared_prefix,
        primary_prefix: args.primary_prefix,
        waypoints_only: args.waypoints_only,
        directed_updates: args.directed_updates,
    };
    let topo = topology(&args.topology, args.seed).map_err(|e| Failure::other(e.to_string()))?;
    let spec = generate(scenario, &topo, &params).map_err(|e| Failure::other(e.to_string()))?;
    // `generate` succeeded with the same arguments, so `layout` cannot fail here.
    let lay = layout(scenario, &topo, &params).map_err(|e| Failure::other(e.to_string()))?;

    let mut json = if args.pretty {
        spec.to_json_pretty()
    } else {
        spec.to_json()
    };
    json.push('\n');
    io::write_output(args.output.as_deref(), json.as_bytes())?;

    let names = |ids: &[u32]| -> Vec<&str> {
        ids.iter()
            .map(|&r| topo.names[r as usize].as_str())
            .collect()
    };
    let moved = if lay.new_edges.is_empty() {
        String::new()
    } else {
        let pairs: Vec<String> = lay
            .egresses
            .iter()
            .zip(&lay.new_edges)
            .map(|(&o, &n)| format!("{} to {}", topo.names[o as usize], topo.names[n as usize]))
            .collect();
        let pairs: Vec<&str> = pairs.iter().map(String::as_str).collect();
        format!(", {} eBGP sessions moved{}", pairs.len(), list(&pairs))
    };
    eprintln!(
        "{} on {} (seed {}): {} routers, {} links, {} sessions, {} updates, {} property entries, \
         {} reflectors{}, {} egress routers{}{moved}",
        scenario.name(),
        args.topology,
        args.seed,
        spec.routers.len(),
        spec.links.len(),
        spec.ibgp.len(),
        spec.updates.len(),
        spec.properties.len(),
        lay.reflectors.len(),
        list(&names(&lay.reflectors)),
        lay.egresses.len(),
        list(&names(&lay.egresses)),
    );
    Ok(())
}
