#!/usr/bin/env python3
"""Emit a public-safe source/config hash inventory; does not run or attest checks."""
import hashlib
import json
import pathlib
import subprocess
from datetime import datetime, timezone

root = pathlib.Path(__file__).resolve().parent.parent
patterns = [
    "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "deny.toml",
    "SECURITY.md", "ROADMAP.md", ".gitleaks.toml", ".gitignore", "tests/compat/*", "LICENSE-*", ".github/workflows/*.yml",
    "crates/*/Cargo.toml", "crates/*/src/**/*.rs", "crates/*/data/*", "crates/*/tests/**/*.rs",
    "docs/security/*.md", "docs/security/verified-inputs-*.json", "docs/dependencies.md", "docs/operations.md",
    "scripts/security-*", "scripts/release-*", "scripts/fuzz-security.sh", "scripts/fuzz-isolated.py", "scripts/tests/*.py",
    "fuzz/Cargo.toml", "fuzz/Cargo.lock", "fuzz/deny.exceptions.toml", "fuzz/README.md", "fuzz/fuzz_targets/*.rs", "fuzz/seeds/**/*", "scripts/test-postgres.sh", "scripts/test-native-limits.py", "scripts/verify-reference.py", "scripts/wordpress-*",
    "examples/wordpress-standard/*", "examples/drupal-standard/*", "docs/compatibility.md",
]
paths = sorted({p for pattern in patterns for p in root.glob(pattern) if p.is_file()})


def git(*args):
    return subprocess.check_output(["git", *args], cwd=root, text=True).strip()


print(json.dumps({
    "schema": 1,
    "recorded_at_utc": datetime.now(timezone.utc).isoformat(),
    "head": git("rev-parse", "HEAD"),
    "working_tree_dirty": bool(git("status", "--porcelain")),
    "scope": "PHC source/configuration only; no test execution or build attestation",
    "sha256": {p.relative_to(root).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
               for p in paths},
}, indent=2))
