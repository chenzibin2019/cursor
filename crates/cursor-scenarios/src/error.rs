//! Errors of the generators.

use std::fmt;

/// Why a topology or an instance could not be generated. Every message names the offending value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GenError {
    /// A topology spec that is not one of `ba:<n>:<m>`, `ring:<n>`, `grid:<w>x<h>`, `abilene`,
    /// `gml:<path>`, or whose numbers are malformed or out of range.
    TopologySpec {
        /// The spec as given.
        spec: String,
        /// What is wrong with it.
        reason: String,
    },
    /// A GML file that could not be read or parsed.
    Gml {
        /// The file.
        path: String,
        /// What went wrong.
        reason: String,
    },
    /// A [`crate::Topology`] that violates its invariants (connected, simple, sorted, at least
    /// three uniquely named routers).
    InvalidTopology(String),
    /// A scenario name not in [`crate::Scenario::ALL`] and not [`crate::CLOS_REFRESH`].
    UnknownScenario(String),
    /// A parameter outside its allowed range, or one that the scenario does not use.
    InvalidParam {
        /// The [`crate::Params`] field.
        name: &'static str,
        /// The value given, formatted.
        value: String,
        /// The rule it breaks.
        reason: String,
    },
    /// An IGP scenario found no flow with a waypoint within its draw budget.
    NoFlows {
        /// The scenario.
        scenario: &'static str,
        /// How many `(s, d)` pairs were drawn.
        draws: usize,
    },
}

impl fmt::Display for GenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GenError::TopologySpec { spec, reason } => {
                write!(f, "bad topology spec {spec:?}: {reason}")
            }
            GenError::Gml { path, reason } => write!(f, "GML file {path:?}: {reason}"),
            GenError::InvalidTopology(m) => write!(f, "invalid topology: {m}"),
            GenError::UnknownScenario(s) => {
                let mut names: Vec<&str> = crate::Scenario::ALL.iter().map(|s| s.name()).collect();
                names.push(crate::clos::CLOS_REFRESH);
                write!(
                    f,
                    "unknown scenario {s:?} (expected one of {})",
                    names.join(", ")
                )
            }
            GenError::InvalidParam {
                name,
                value,
                reason,
            } => write!(f, "invalid parameter {name} = {value}: {reason}"),
            GenError::NoFlows { scenario, draws } => write!(
                f,
                "{scenario}: none of {draws} drawn (source, destination) pairs has a router \
                 other than its endpoints on every shortest path"
            ),
        }
    }
}

impl std::error::Error for GenError {}

pub(crate) fn param(
    name: &'static str,
    value: impl fmt::Display,
    reason: impl Into<String>,
) -> GenError {
    GenError::InvalidParam {
        name,
        value: value.to_string(),
        reason: reason.into(),
    }
}
