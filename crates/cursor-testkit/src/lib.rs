//! Test-only code: a random instance builder, paper-literal symbolic references and a
//! brute-force evaluation for tiny instances (design.md, section 13). Never a dependency of the
//! tool.
//!
//! This is the one place in the workspace where configuration states are enumerated: the
//! brute force builds the concrete configuration of each of the `2^n` assignments and runs
//! plain Dijkstra, a plain BiNode evaluation or plain eBGP on it.
//!
//! - [`rng`]: a small seeded PRNG (SplitMix64), so every test is deterministic.
//! - [`gen`]: random small networks: IGP-only ones with `set_weight`, `add_link` and
//!   `remove_link` updates, BGP ones that also change iBGP sessions and external routes, and
//!   ones with eBGP sessions between the routers.
//! - [`reference`](mod@reference): Alg. 1 to 3 of the paper over BDD guards, in the
//!   executor's own context.
//! - [`bgp_reference`]: the pull form of Eq. 6 over the BiNode RMG, in the same way.
//! - [`brute`]: concrete configurations, distances, next hops, BiNode selections and property
//!   checks.
//! - [`path_vector`]: eBGP between the routers of a concrete configuration.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod bgp_reference;
pub mod brute;
pub mod gen;
pub mod path_vector;
pub mod reference;
pub mod rng;

pub use rng::Rng;
