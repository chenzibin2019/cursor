//! Test-only code: a random instance builder, paper-literal symbolic references and a
//! brute-force evaluation for tiny instances (design.md, section 13). Never a dependency of the
//! tool.
//!
//! This is the one place in the workspace where configuration states are enumerated: the
//! brute force builds the concrete configuration of each of the `2^n` assignments and runs
//! plain Dijkstra on it.
//!
//! - [`rng`]: a small seeded PRNG (SplitMix64), so every test is deterministic.
//! - [`gen`]: random small networks with `set_weight`, `add_link` and `remove_link` updates.
//! - [`reference`]: Alg. 1 to 3 of the paper over BDD guards, in the executor's own context.
//! - [`brute`]: concrete configurations, distances, next hops and property checks.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod brute;
pub mod gen;
pub mod reference;
pub mod rng;

pub use rng::Rng;
