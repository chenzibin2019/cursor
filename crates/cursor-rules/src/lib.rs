//! Clause database, A-B rules, stringent rules and level-based synthesis. See docs/design.md,
//! section 5.
//!
//! Update ids are plain `u32` indices into the network's update list; this crate does not depend
//! on the model. The flow is: collect violation cubes as clauses in a [`ClauseDb`],
//! [`ClauseDb::normalize`] it, [`synthesize_levels`], flatten with [`sequence`], and confirm with
//! [`check_sequence`].

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod clause;
mod synth;

pub use clause::{ClauseDb, Lit, NormalizeStats, SubsumptionIndex, UpdateId};
pub use synth::{check_sequence, sequence, synthesize_levels, CheckError, Levels, SynthError};
