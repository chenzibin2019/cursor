//! Symbolic execution engine: guarded values, the IGP executor, properties over label DAGs and
//! the pipeline. See docs/design.md, sections 6 to 10.
//!
//! Every configuration state is handled at once: each update `u` is a Boolean variable `v_u`,
//! and every intermediate result carries a BDD guard saying in which states it holds. Nothing in
//! this crate instantiates a configuration state or computes routing for one concrete
//! assignment (design.md, ground rule 1). The only point evaluations are the corner checks of a
//! finished violation BDD (all-false and all-true) and the final sequence check against the
//! derived clauses.
//!
//! - [`sym`]: per-worker context (BDD manager, update variables), guarded values, `sweep`.
//! - [`igp`]: the graph abstraction and the symbolic Dijkstra that builds a label DAG.
//! - [`order`]: the boundary order of the BDD variables of an IGP run (graph part).
//! - [`bgp`]: the route multiplexing graph, prefix classes and BGP selection (Eq. 6, Eq. 9).
//! - [`ebgp`]: the symbolic path-vector run of a network with eBGP sessions between its routers.
//! - [`fwd`]: waypoint and multi-path violations as dynamic programs over a label DAG.
//! - [`blocks`]: biconnected components of the IGP graph and the reductions they allow.
//! - [`pipeline`]: slicing into tasks, the parallel run, merging, synthesis (level-based, with
//!   the exact search on the A-B rules as the fallback).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod bgp;
pub mod blocks;
pub mod ebgp;
pub mod fwd;
pub mod igp;
pub mod order;
pub mod pipeline;
pub mod sym;

pub use cursor_bdd as bdd;
pub use cursor_model as model;
pub use cursor_rules as rules;

pub use pipeline::{
    analyze, analyze_for_synthesis, synthesize, synthesize_with, Analysis, Corner, Error,
    FallbackStats, LearnStats, Options, Output, Stats, UnsafeInstance,
};
