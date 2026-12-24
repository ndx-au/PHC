#!/usr/bin/env bash
# Reproducible local equivalent of the repository engineering security gates.
# Run from any directory. Use CARGO_TARGET_DIR to avoid another build's lock.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
python3 -m unittest discover -s scripts/tests
cargo build --release -p phc-cli --locked
cargo audit --version
cargo audit
cargo deny --version
cargo deny check
# Secret scanning and disposable PostgreSQL/TLS checks are separate CI jobs.
# Tool failures fail this command; missing scanners are never treated as a pass.
