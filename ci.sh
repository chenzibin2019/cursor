#!/usr/bin/env bash
# Formatting, lints and the full test suite. Run from the repository root.
set -euo pipefail
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --release
