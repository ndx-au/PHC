#!/usr/bin/env bash
# Requires cargo-fuzz 0.13.1 and the pinned nightly. Never executes fuzz bytes as PHP.
set -euo pipefail
cd "$(dirname "$0")/.."
phc_fuzz_seconds=${PHC_FUZZ_SECONDS:-30}
[[ "$phc_fuzz_seconds" =~ ^[0-9]+$ ]] && (( phc_fuzz_seconds >= 1 && phc_fuzz_seconds <= 3600 ))
# Resolve/build once so declared dependency edits settle before the lock immutability check.
cargo +nightly-2026-10-24 fuzz build --fuzz-dir fuzz
phc_fuzz_lock=$(sha256sum fuzz/Cargo.lock)
# HTTP/2 framing remains an explicit remaining R06 target (not listed here).
phc_fuzz_targets=(php_parser fastcgi_params fastcgi_transport native_inputs multipart_body array_walk_refs)
for phc_fuzz_target in "${phc_fuzz_targets[@]}"; do
    mkdir -p "fuzz/corpus/$phc_fuzz_target" "fuzz/artifacts/$phc_fuzz_target"
    if [ -d "fuzz/seeds/$phc_fuzz_target" ]; then
        cp fuzz/seeds/"$phc_fuzz_target"/* "fuzz/corpus/$phc_fuzz_target/"
    fi
    timeout "$((phc_fuzz_seconds + 900))" cargo +nightly-2026-10-24 fuzz run "$phc_fuzz_target" --fuzz-dir fuzz \
        -- -seed=424242 -max_total_time="$phc_fuzz_seconds" -timeout=5 -rss_limit_mb=1024 \
        -max_len=16384 -artifact_prefix="fuzz/artifacts/$phc_fuzz_target/"
    test "$phc_fuzz_lock" = "$(sha256sum fuzz/Cargo.lock)"
done
