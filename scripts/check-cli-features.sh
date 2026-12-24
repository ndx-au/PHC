#!/usr/bin/env bash
# Compare two built executables, so changing feature sets cannot overwrite a test input.
set -euo pipefail
if [[ $# != 2 ]]; then
    echo "usage: $0 DEFAULT_CLI MINIMAL_CLI" >&2
    exit 2
fi
probe() {
    "$1" -r 'echo extension_loaded("xsl") ? "xsl" : "-", "|", function_exists("phc_markdown_to_xml") ? "markdown" : "-";'
}
default=$(probe "$1")
minimal=$(probe "$2")
if [[ "$default" != 'xsl|markdown' || "$minimal" != '-|-' ]]; then
    printf 'unexpected capabilities (default=%s, minimal=%s)\n' "$default" "$minimal" >&2
    exit 1
fi
printf 'feature checks passed (default=%s, minimal=%s)\n' "$default" "$minimal"
