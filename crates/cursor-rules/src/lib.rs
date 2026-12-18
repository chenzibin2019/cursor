//! Clause database, A-B rules, stringent rules and level-based synthesis. See docs/design.md,
//! section 5.
//!
//! Update ids are plain `u32` indices into the network's update list; this crate does not depend
//! on the model. The flow is: collect violation cubes as clauses in a [`ClauseDb`],
//! [`ClauseDb::normalize`] it, [`synthesize_levels`], flatten with [`sequence`], and confirm with
//! [`check_sequence`].
//!
//! When the stringent rules are cyclic, [`synthesize_ab`] searches exactly on the A-B rules
//! instead, with a CDCL solver or with [`AbSearch::Learn`] (the loop of the level-based
//! synthesis on the A-B rules, learning a new A-B rule at every dead end), and either finds an
//! order (as [`Levels`], via [`levels_from_order`]) or names a subset of the rules that has
//! none. [`write_smt2`] writes the same problem for an external SMT solver.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod ab;
mod acyclic;
mod clause;
mod sat;
mod smtlib;
mod synth;

pub use ab::{levels_from_order, synthesize_ab, AbError, AbOptions, AbOrder, AbSearch, AbStats};
#[doc(hidden)]
pub use ab::{synthesize_ab_tuned, AbTuning};
pub use clause::{ClauseDb, Lit, NormalizeStats, SubsumptionIndex, UpdateId};
pub use smtlib::write_smt2;
pub use synth::{check_sequence, sequence, synthesize_levels, CheckError, Levels, SynthError};
