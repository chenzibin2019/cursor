//! Topologies and generators for the paper's nine evaluation scenarios and for
//! `fm2mcrr-rehome`, which adds eBGP changes to one of them. See docs/design.md, section 11.
//!
//! [`topology`] builds a [`Topology`]; [`generate`] turns it into a [`cursor_model::Spec`] for one
//! [`Scenario`]; [`layout`] exposes the choices behind it (reflectors, clusters, egresses, sides,
//! weights). Everything is a pure function of its arguments and the seeds in them.
//!
//! The generators build instances, they never evaluate one: the only analyses they run are plain
//! graph algorithms on the topology and its initial weights (design.md, ground rule 1).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod graph;
mod rng;
mod scenario;
mod topology;

pub use error::GenError;
pub use rng::Rng;
pub use scenario::{generate, layout, primary_sources, Layout, Params, Scenario};
pub use topology::{parse_gml, topology, Topology};
