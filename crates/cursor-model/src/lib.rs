//! Network model: JSON spec, lowered IR with guarded facts, validation. See docs/design.md,
//! section 4.
//!
//! - [`spec`]: serde types that mirror the JSON input one to one.
//! - [`Network`]: the lowered IR, built and validated by [`Network::from_spec`]. Every
//!   configuration element is a guarded fact whose [`Presence`] depends on at most one update.
//!
//! Nothing in this crate evaluates a configuration at a concrete assignment of the update
//! variables (design.md, ground rule 1).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod ir;
mod lower;
pub mod spec;

pub use error::ModelError;
pub use ir::*;
pub use spec::Spec;
