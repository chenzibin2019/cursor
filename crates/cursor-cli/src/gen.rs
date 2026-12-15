//! `cursor gen`: one evaluation instance as JSON (design.md, sections 11 and 12).

use std::path::PathBuf;

use clap::Args;
use cursor_scenarios::{generate, layout, topology, Params, Scenario};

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

Topologies (--topology):
  abilene         the 11-router, 14-link Abilene backbone
  ring:<n>        a ring of n >= 3 routers
  grid:<w>x<h>    a w by h grid
  ba:<n>:<m>      Barabasi-Albert: a clique on m + 1 routers, then each new router attaches
                  to m existing ones chosen by degree; n routers in total; uses --seed
  gml:<path>      a Topology Zoo GML file (largest connected component)

The instance goes to standard output (or -o FILE); a one-line summary goes to standard error.
Exit codes: 0 success, 1 failure (unknown scenario or topology, invalid parameter, unwritable
output), 2 usage error.";

/// Generate an evaluation instance (a JSON network model) for one of the paper's scenarios.
#[derive(Args, Debug)]
#[command(after_help = SCENARIOS)]
pub struct GenArgs {
    /// Scenario: fm2scrr, scrr2fm, fm2mcrr, mcrr2fm, fm2msrr, double-igp, halve-igp,
    /// acquisition, split or fm2mcrr-rehome (described below).
    pub scenario: String,
    /// Topology spec: abilene, ring:<n>, grid:<w>x<h>, ba:<n>:<m> or gml:<path>.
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

/// Runs `cursor gen`.
pub fn run(args: &GenArgs) -> Result<(), Failure> {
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
