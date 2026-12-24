#!/usr/bin/env bash
# Compare a build or lint record to the currently checked out release candidate.
set -euo pipefail
if [[ $# != 2 ]]; then
    echo "usage: $0 FULL_TESTED_COMMIT CARGO_LOCK_SHA256" >&2
    exit 2
fi
cd "$(git rev-parse --show-toplevel)"
candidate=$(git rev-parse --verify HEAD)
if [[ "$1" != "$candidate" ]]; then
    echo "Tested revision differs from candidate $candidate" >&2
    exit 1
fi
lock=$(git show HEAD:Cargo.lock | sha256sum)
lock=${lock%% *}
if [[ "$2" != "$lock" ]]; then
    echo "Reported Cargo.lock digest differs from candidate $lock" >&2
    exit 1
fi
printf '%s  Cargo.lock\n' "$lock" | sha256sum --check -
printf 'Candidate %s matches Cargo.lock %s\n' "$candidate" "$lock"
