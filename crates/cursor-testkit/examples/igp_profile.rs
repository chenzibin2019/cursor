//! Where the IGP analysis spends its time and its BDD nodes, one line per destination and per
//! property instance.
//!
//! ```text
//! cargo run -p cursor-testkit --release --example igp_profile -- <scenario> <topology> \
//!     [--flows F] [--seed S] [--max-nodes N] [--no-ecmp] [--order first-use|boundary] \
//!     [--only ROUTER] [--no-refine] [--cover-order same|weight]
//! ```
//!
//! Generates the instance as `cursor gen` does and runs, for every destination router of a
//! property instance (or only `ROUTER`), the symbolic Dijkstra towards it with the sources as
//! targets on the whole graph (no restriction by the block-cut tree), with the update set refined
//! as the pipeline does (`igp::run_refined`; `--no-refine`: one run with every update of the
//! corridor), then each instance's violation and its cover. The work is the pipeline's, one destination after the other on one
//! thread, with a fresh context per destination so that the counters are per destination, and
//! the pipeline's node budget (`Ctx::set_node_budget`). The run may garbage-collect (`collect`
//! set); after the run and after every instance the manager is collected down to the label DAG.
//!
//! Per destination: targets, runs made (rounds of the refinement), variables of the last run,
//! labels, next hops, queue pushes and pruned pushes (all rounds), time of all rounds, nodes in
//! the manager after the last run, the manager's peak over all rounds, collections during the
//! runs, live nodes after a collection that keeps the label DAG. Per instance: labels of the
//! source, time of the property's dynamic program, nodes and support of the violation, time of
//! the cover (`Ctx::emit_clauses` into a fresh clause database, in the context's cover manager),
//! its cubes and literals, the cover manager's collections during the extraction, nodes in the
//! main manager, and what the variable order of the extraction was (`Ctx::set_cover_order`,
//! default `weight`): `order same` (the run's order), `order weight (rebuilt N)` when the
//! violation was rebuilt in the weight order, with N nodes, and extracted there, `order same
//! (rebuilt N)` when the rebuild (`-` if it gave up) was not used; then the rebuild's time and
//! the extraction's (the cover time minus the rebuild). The last line sums the times; "over the node limit" counts the destinations
//! whose run, a property or a cover exceeded `--max-nodes`; the largest peak is over both
//! managers.

use std::collections::BTreeMap;
use std::process::ExitCode;
use std::time::Instant;

use cursor_core::fwd::{multipath_violation, waypoint_violation, FwdScratch};
use cursor_core::igp::{self, Graph, IgpOptions, IgpScratch, LabelDag, VarOrder};
use cursor_core::rules::ClauseDb;
use cursor_core::sym::{CoverError, CoverOrder, CoverReport, Ctx};
use cursor_model::{Network, Property, PropertyKind, Target};
use cursor_scenarios::{generate, topology, Params, Scenario};

fn usage() -> ExitCode {
    eprintln!(
        "usage: igp_profile <scenario> <topology> [--flows F] [--seed S] [--max-nodes N] \
         [--no-ecmp] [--order first-use|boundary] [--only ROUTER] [--no-refine] \
         [--cover-order same|weight]"
    );
    ExitCode::from(2)
}

/// Command line.
struct Args {
    scenario: Scenario,
    topology: String,
    params: Params,
    max_nodes: usize,
    ecmp: bool,
    order: VarOrder,
    only: Option<String>,
    refine: bool,
    cover_order: CoverOrder,
}

fn parse(args: &[String]) -> Option<Args> {
    let [scenario, topology, rest @ ..] = args else {
        return None;
    };
    let mut a = Args {
        scenario: scenario.parse().ok()?,
        topology: topology.clone(),
        params: Params::default(),
        max_nodes: cursor_core::Options::default().max_bdd_nodes,
        ecmp: true,
        order: VarOrder::default(),
        only: None,
        refine: true,
        cover_order: CoverOrder::default(),
    };
    let mut it = rest.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--no-ecmp" => a.ecmp = false,
            "--no-refine" => a.refine = false,
            "--flows" => a.params.flows = it.next()?.parse().ok()?,
            "--seed" => a.params.seed = it.next()?.parse().ok()?,
            "--max-nodes" => a.max_nodes = it.next()?.parse().ok()?,
            "--only" => a.only = Some(it.next()?.clone()),
            "--cover-order" => {
                a.cover_order = match it.next()?.as_str() {
                    "same" => CoverOrder::Same,
                    "weight" => CoverOrder::Weight,
                    _ => return None,
                }
            }
            "--order" => {
                a.order = match it.next()?.as_str() {
                    "first-use" => VarOrder::FirstUse,
                    "boundary" => VarOrder::Boundary,
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    Some(a)
}

fn order_used(r: &CoverReport) -> String {
    match (r.used, r.rebuilt, r.rebuilt_nodes) {
        (true, _, Some(n)) => format!("order weight (rebuilt {n})"),
        (true, _, None) => "order weight".to_string(),
        (false, true, Some(n)) => format!("order same (rebuilt {n})"),
        (false, true, None) => "order same (rebuilt -)".to_string(),
        (false, false, _) => "order same".to_string(),
    }
}

fn describe(net: &Network, p: &Property) -> String {
    match p.kind {
        PropertyKind::Reachability => "reachability".to_string(),
        PropertyKind::Waypoint { via } => format!("via {}", net.router_name(via)),
        PropertyKind::MultiPath { min_paths } => format!("{min_paths} paths"),
    }
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(args) = parse(&argv) else {
        return usage();
    };
    let spec = match topology(&args.topology, args.params.seed)
        .and_then(|t| generate(args.scenario, &t, &args.params))
    {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let net = match Network::from_spec(&spec) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("invalid instance: {e}");
            return ExitCode::from(1);
        }
    };
    let nu = net.num_updates();
    println!(
        "instance: {} {} seed {}: {} routers, {} updates, {} property instances",
        args.scenario,
        args.topology,
        args.params.seed,
        net.num_routers(),
        nu,
        net.properties.len()
    );
    let g = Graph::from_network(&net);
    let mut tasks: BTreeMap<u32, Vec<(usize, Property)>> = BTreeMap::new();
    for (i, p) in net.properties.iter().enumerate() {
        if let Target::Router(d) = p.dst {
            tasks.entry(d).or_default().push((i, *p));
        }
    }
    let opts = IgpOptions {
        ecmp: args.ecmp,
        max_nodes: args.max_nodes,
        collect: true,
        order: args.order,
    };
    let total = Instant::now();
    let (mut sum_run, mut sum_dp, mut sum_cover) = (0.0f64, 0.0f64, 0.0f64);
    let (mut dests, mut failed, mut peak_all) = (0usize, 0usize, 0usize);
    let mut scratch = IgpScratch::new();
    let mut dag = LabelDag::new();
    let mut fwd = FwdScratch::new();
    let mut db = ClauseDb::new();
    for (&dest, props) in &tasks {
        if args
            .only
            .as_deref()
            .is_some_and(|o| o != net.router_name(dest))
        {
            continue;
        }
        dests += 1;
        let mut ctx = Ctx::new(nu);
        ctx.set_node_budget(args.max_nodes);
        ctx.set_cover_order(args.cover_order);
        let mut targets: Vec<u32> = props.iter().map(|&(_, p)| p.src).collect();
        targets.sort_unstable();
        targets.dedup();
        let t = Instant::now();
        let r = if args.refine {
            igp::run_refined(
                &mut ctx,
                &g,
                dest,
                &targets,
                None,
                &opts,
                &mut scratch,
                &mut dag,
            )
        } else {
            igp::run(&mut ctx, &g, dest, &targets, &opts, &mut scratch, &mut dag).map(|()| 1)
        };
        let rounds = r.map_or_else(|_| "-".to_string(), |r| r.to_string());
        let run_s = t.elapsed().as_secs_f64();
        sum_run += run_s;
        let st = ctx.mgr.stats();
        let after = ctx.mgr.num_nodes();
        let peak = st.peak_nodes.max(after);
        peak_all = peak_all.max(peak);
        print!(
            "dest {}: targets {}, rounds {}, vars {}, labels {}, hops {}, pushes {}, pruned {}, \
             run {:.3} s, nodes {}, peak {}, collections {}",
            net.router_name(dest),
            targets.len(),
            rounds,
            ctx.vars.num_vars(),
            dag.labels.len(),
            dag.edges.len(),
            ctx.stats.heap_pushes,
            ctx.stats.pruned_pushes,
            run_s,
            after,
            peak,
            st.gcs,
        );
        if let Err(e) = r {
            println!(", OVER THE NODE LIMIT ({} of {})", e.nodes, e.limit);
            failed += 1;
            continue;
        }
        igp::collect_keeping(&mut ctx, &mut dag);
        println!(", live {}", ctx.mgr.num_nodes());
        let mut over = false;
        for &(i, p) in props {
            let t = Instant::now();
            let viol = match p.kind {
                PropertyKind::Reachability => !dag.settled[p.src as usize],
                PropertyKind::Waypoint { via } => {
                    waypoint_violation(&mut ctx.mgr, &dag, p.src, via, &mut fwd)
                }
                PropertyKind::MultiPath { min_paths } => {
                    multipath_violation(&mut ctx.mgr, &dag, p.src, min_paths, &mut fwd)
                }
            };
            let dp_s = t.elapsed().as_secs_f64();
            sum_dp += dp_s;
            print!(
                "  instance {i} {} -> {} {}: labels of the source {}, property {:.3} s",
                net.router_name(p.src),
                net.router_name(dest),
                describe(&net, &p),
                dag.by_node[p.src as usize].len(),
                dp_s,
            );
            peak_all = peak_all.max(ctx.mgr.stats().peak_nodes);
            if ctx.mgr.overflowed() {
                // Every handle is meaningless from here on: the pipeline fails the task.
                println!(
                    ", OVER THE NODE LIMIT ({} of {})",
                    ctx.mgr.num_nodes(),
                    args.max_nodes
                );
                over = true;
                break;
            }
            let nodes = ctx.mgr.node_count(viol);
            let support = ctx.mgr.support(viol).len();
            let collections = ctx.stats.cover_collections;
            let t = Instant::now();
            db.clear();
            let r = ctx.emit_clauses(viol, 0, usize::MAX, &mut db);
            let cover_s = t.elapsed().as_secs_f64();
            sum_cover += cover_s;
            peak_all = peak_all.max(ctx.cover_stats().peak_nodes);
            let rep = ctx.last_cover();
            let rebuild_s = rep.rebuild_time.as_secs_f64();
            print!(
                ", violation {nodes} nodes over {support} variables, cover {cover_s:.3} s, {}, \
                 rebuild {rebuild_s:.3} s, extraction {:.3} s",
                order_used(&rep),
                cover_s - rebuild_s
            );
            match r {
                Ok(cubes) => println!(
                    ", {} cubes, {} literals, {} collections, manager {} nodes",
                    cubes,
                    db.num_lits(),
                    ctx.stats.cover_collections - collections,
                    ctx.mgr.num_nodes(),
                ),
                Err(CoverError::TooManyNodes { limit }) => {
                    println!(", OVER THE NODE LIMIT ({} of {limit})", ctx.cover_nodes());
                    over = true;
                    break;
                }
                Err(e @ CoverError::TooManyCubes { .. }) => unreachable!("no cube limit: {e:?}"),
            }
            fwd.forget_handles();
            igp::collect_keeping(&mut ctx, &mut dag);
        }
        failed += usize::from(over);
    }
    println!(
        "total {:.3} s: runs {:.3} s, properties {:.3} s, covers {:.3} s; {} destinations, {} over \
         the node limit; largest peak {} nodes",
        total.elapsed().as_secs_f64(),
        sum_run,
        sum_dp,
        sum_cover,
        dests,
        failed,
        peak_all
    );
    ExitCode::SUCCESS
}
