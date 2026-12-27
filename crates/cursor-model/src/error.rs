//! Errors from parsing, lowering and validation.

use std::fmt;

/// Why a spec could not be turned into a [`crate::Network`]. Every variant names the routers,
/// prefixes, updates or properties involved; `context` fields say where in the spec the problem
/// is (for example `link 3` or `update "u2"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelError {
    /// The JSON text could not be parsed into a spec.
    Json(String),
    /// Two routers have the same name.
    DuplicateRouter {
        /// The name.
        name: String,
    },
    /// Two updates have the same name.
    DuplicateUpdate {
        /// The name.
        name: String,
    },
    /// A router name that is not in `routers`.
    UnknownRouter {
        /// The name.
        name: String,
        /// Where it was used.
        context: String,
    },
    /// A prefix name that no external route announces.
    UnknownPrefix {
        /// The name.
        name: String,
        /// Where it was used.
        context: String,
    },
    /// A link or session from a router to itself.
    SelfLoop {
        /// The router.
        router: String,
        /// Where it was used.
        context: String,
    },
    /// Two initial links between the same routers.
    DuplicateLink {
        /// One endpoint.
        a: String,
        /// The other endpoint.
        b: String,
    },
    /// Two initial sessions between the same routers (in either orientation).
    DuplicateSession {
        /// One router.
        a: String,
        /// The other router.
        b: String,
    },
    /// Two initial eBGP sessions between the same routers.
    DuplicateEbgp {
        /// One router.
        a: String,
        /// The other router.
        b: String,
    },
    /// Two AS numbers for the same router.
    DuplicateAsn {
        /// The router.
        router: String,
    },
    /// An AS number of [`crate::RESERVED_ASNS`].
    ReservedAsn {
        /// The router.
        router: String,
        /// The AS number.
        asn: u32,
    },
    /// An eBGP session at a router without an AS number.
    MissingAsn {
        /// The router.
        router: String,
        /// Where it was used.
        context: String,
    },
    /// An eBGP session inside one AS, or an iBGP session between two.
    WrongSessionType {
        /// One router.
        a: String,
        /// AS number of `a`.
        asn_a: u32,
        /// The other router.
        b: String,
        /// AS number of `b`.
        asn_b: u32,
        /// Where it was used.
        context: String,
    },
    /// Two initial external routes for the same prefix at the same router.
    DuplicateExternal {
        /// The router.
        router: String,
        /// The prefix.
        prefix: String,
    },
    /// A link weight outside `1..=16_777_215`.
    WeightOutOfRange {
        /// The weight.
        weight: u32,
        /// Where it was used.
        context: String,
    },
    /// A link with neither `weight` nor both `weight_ab` and `weight_ba`, or with both forms.
    BadLinkWeights {
        /// Where it was used.
        context: String,
    },
    /// An update removes or modifies an element that does not exist.
    Missing {
        /// The element, for example `session R1-R4`.
        element: String,
        /// The update.
        update: String,
    },
    /// An update adds an element that already exists.
    AlreadyExists {
        /// The element.
        element: String,
        /// The update.
        update: String,
    },
    /// One configuration element is touched by two updates (or twice by one update). Every
    /// mutable element must belong to exactly one update.
    TouchedTwice {
        /// The element.
        element: String,
        /// The first update touching it.
        first: String,
        /// The second update touching it (may equal `first`).
        second: String,
    },
    /// A property that is malformed apart from unknown names.
    BadProperty {
        /// Index of the property in the spec.
        index: usize,
        /// What is wrong.
        reason: String,
    },
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelError::Json(e) => write!(f, "invalid JSON spec: {e}"),
            ModelError::DuplicateRouter { name } => write!(f, "duplicate router name \"{name}\""),
            ModelError::DuplicateUpdate { name } => write!(f, "duplicate update name \"{name}\""),
            ModelError::UnknownRouter { name, context } => {
                write!(f, "unknown router \"{name}\" in {context}")
            }
            ModelError::UnknownPrefix { name, context } => {
                write!(f, "unknown prefix \"{name}\" in {context}")
            }
            ModelError::SelfLoop { router, context } => {
                write!(f, "{context} connects router \"{router}\" to itself")
            }
            ModelError::DuplicateLink { a, b } => {
                write!(f, "duplicate link between \"{a}\" and \"{b}\"")
            }
            ModelError::DuplicateSession { a, b } => {
                write!(f, "duplicate iBGP session between \"{a}\" and \"{b}\"")
            }
            ModelError::DuplicateEbgp { a, b } => {
                write!(f, "duplicate eBGP session between \"{a}\" and \"{b}\"")
            }
            ModelError::DuplicateAsn { router } => {
                write!(f, "router \"{router}\" has two AS numbers")
            }
            ModelError::ReservedAsn { router, asn } => {
                write!(f, "AS number {asn} of router \"{router}\" is reserved")
            }
            ModelError::MissingAsn { router, context } => {
                write!(f, "router \"{router}\" in {context} has no AS number")
            }
            ModelError::WrongSessionType {
                a,
                asn_a,
                b,
                asn_b,
                context,
            } => {
                if asn_a == asn_b {
                    write!(
                        f,
                        "{context} is an eBGP session, but \"{a}\" and \"{b}\" are both in AS {asn_a}"
                    )
                } else {
                    write!(
                        f,
                        "{context} is an iBGP session, but \"{a}\" is in AS {asn_a} and \"{b}\" in AS {asn_b}"
                    )
                }
            }
            ModelError::DuplicateExternal { router, prefix } => write!(
                f,
                "duplicate external route for prefix \"{prefix}\" at router \"{router}\""
            ),
            ModelError::WeightOutOfRange { weight, context } => write!(
                f,
                "weight {weight} in {context} is outside {}..={}",
                crate::MIN_WEIGHT,
                crate::MAX_WEIGHT
            ),
            ModelError::BadLinkWeights { context } => write!(
                f,
                "{context} must give either \"weight\" or both \"weight_ab\" and \"weight_ba\""
            ),
            ModelError::Missing { element, update } => {
                write!(
                    f,
                    "update \"{update}\" changes {element}, which does not exist"
                )
            }
            ModelError::AlreadyExists { element, update } => {
                write!(
                    f,
                    "update \"{update}\" adds {element}, which already exists"
                )
            }
            ModelError::TouchedTwice {
                element,
                first,
                second,
            } => {
                if first == second {
                    write!(f, "{element} is changed twice by update \"{first}\"")
                } else {
                    write!(
                        f,
                        "{element} is changed by both update \"{first}\" and update \"{second}\""
                    )
                }
            }
            ModelError::BadProperty { index, reason } => write!(f, "property {index}: {reason}"),
        }
    }
}

impl std::error::Error for ModelError {}
