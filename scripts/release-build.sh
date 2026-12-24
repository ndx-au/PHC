#!/usr/bin/env bash
# Builds local evidence only. Does not publish. Run on a clean, reviewed revision for release.
set -euo pipefail
cd "$(dirname "$0")/.."
phc_release_output=${1:?Usage: release-build.sh NEW_OUTPUT_DIRECTORY}
test ! -e "$phc_release_output"
phc_release_target=$(rustc -vV | sed -n 's/^host: //p')
phc_release_epoch=$(git show -s --format=%ct HEAD)
phc_release_metadata=$(mktemp)
trap 'rm -f "$phc_release_metadata"' EXIT
cargo metadata --locked --offline --filter-platform "$phc_release_target" --format-version 1 > "$phc_release_metadata"
SOURCE_DATE_EPOCH="$phc_release_epoch" RUSTFLAGS="--remap-path-prefix=$PWD=/usr/src/phc" \
    cargo build --release -p phc-cli --locked --offline
python3 scripts/release-evidence.py bundle --binary "${CARGO_TARGET_DIR:-target}/release/phc" \
    --output "$phc_release_output" --metadata "$phc_release_metadata"
if [ -n "${PHC_RELEASE_SIGNING_KEY:-}" ]; then
    ssh-keygen -Y sign -f "$PHC_RELEASE_SIGNING_KEY" -n phc-release "$phc_release_output/SHA256SUMS"
fi
