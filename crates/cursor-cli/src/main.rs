//! Command-line front end: `cursor gen`, `cursor synth`. See docs/design.md, section 12.

#![forbid(unsafe_code)]
// The clap doc comments are the `--help` text, where `<n>` is a placeholder, not an HTML tag.
#![allow(rustdoc::invalid_html_tags)]

mod gen;
mod io;
mod synth;

/// Reading an instance makes millions of small allocations, and freeing them again costs the
/// system allocator almost as much; with mimalloc a whole run on a large instance takes about a
/// third less time, at the price of more peak memory (docs/design.md, section 12).
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Exit codes shared by the help texts and the code, so that they cannot drift apart.
pub mod exit {
    /// Success.
    pub const OK: u8 = 0;
    /// Anything that is neither a usage error nor one of the synthesis outcomes below.
    pub const FAILURE: u8 = 1;
    /// The initial or the target configuration violates a property.
    pub const UNSAFE: u8 = 3;
    /// The stringent rules are cyclic and the exact search is off (`--no-fallback`).
    pub const CYCLIC: u8 = 4;
    /// No order of the updates keeps every intermediate configuration safe.
    pub const NO_ORDER: u8 = 5;
}

const EXIT_CODES: &str = "\
Exit codes:
  0  success
  1  any other failure: unreadable or unwritable file, invalid JSON, invalid model, unknown
     scenario or topology, invalid generator parameter, unsupported input, budget exceeded
  2  usage error (malformed command line)
  3  synth: the initial or the target configuration violates a property
  4  synth --no-fallback: the stringent rules are cyclic, so the level-based synthesis finds
     no order (a safe order may still exist)
  5  synth: no order of the updates keeps every intermediate configuration safe";

/// Synthesizes safe orders of network configuration updates (CURSOR: Configuration Update
/// Synthesis Through Order Rules).
#[derive(Parser)]
#[command(
    name = "cursor",
    version,
    about = "Synthesize a safe order of network configuration updates (CURSOR)",
    long_about = "Synthesize a safe order of network configuration updates (CURSOR).\n\n\
                  Given an initial configuration, a set of updates leading to a target \
                  configuration and safety properties, `cursor synth` finds an order of the \
                  updates in which every intermediate configuration satisfies the properties. \
                  `cursor gen` builds evaluation instances from the paper's nine scenarios, \
                  from fm2mcrr-rehome, which also moves eBGP sessions, and from clos-refresh, \
                  a hardware refresh of a data-center fabric that routes with eBGP.",
    after_help = EXIT_CODES
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Gen(gen::GenArgs),
    Synth(synth::SynthArgs),
}

/// A failure to report on stderr, with the process exit code it maps to.
#[derive(Debug)]
pub struct Failure {
    /// One of the codes in [`exit`].
    pub code: u8,
    /// Readable text with names, never ids.
    pub message: String,
}

impl Failure {
    /// A failure with exit code [`exit::FAILURE`].
    pub fn other(message: impl Into<String>) -> Self {
        Failure {
            code: exit::FAILURE,
            message: message.into(),
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let (name, result) = match &cli.command {
        Command::Gen(args) => ("gen", gen::run(args)),
        Command::Synth(args) => ("synth", synth::run(args)),
    };
    match result {
        Ok(()) => ExitCode::from(exit::OK),
        Err(f) => {
            eprintln!("cursor {name}: error: {}", f.message);
            ExitCode::from(f.code)
        }
    }
}
