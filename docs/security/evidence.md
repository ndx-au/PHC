# Security evidence index

Latest integration refresh: [committed-source verification](integration-2026-10-26.md)
and [its input inventory](source-inventory-2026-10-26-2.json). Earlier records below
retain their original snapshot boundaries.

Assessment: 2026-10-25. Starting HEAD: `f7aa77cb3d26727ea8c703b47aba76a70d0eff00`.
The starting tree already contained staged/unstaged compatibility work; this review
assessed the working tree and did not commit or attribute those changes. A HEAD alone
therefore cannot reproduce these results. Checks ran while the tree was mutable;
a final manifest is not a retroactive binding of earlier results to later source. Generate a source hash manifest with
`scripts/security-evidence.py` and retain it with command results. Any subsequent edits
invalidate the corresponding hashes and may require repeating affected checks.

## Source and verification index

| ID | Evidence | Reproduction / intended enforcement |
|---|---|---|
| E01 | [Workspace lint](../../Cargo.toml), crate manifests and crate-root `forbid` attributes | `cargo clippy --workspace --all-targets --locked -- -D warnings`; compiler rejects unsafe project code. |
| E02 | [Architecture and threat model](architecture.md), [control map](controls.md), [register](remediation.md) | Source review; require boundary review in PR. Documents are design evidence, not operational effectiveness. |
| E03 | [Dedicated pool](../../crates/phc-server/src/pool.rs), [engine](../../crates/phc-server/src/engine.rs), [hardening tests](../../crates/phc-server/tests/hardening.rs) | `cargo test -p phc-server --locked`; bounded queue/panic recovery and cancelled queued/running ownership. |
| E04 | [Filesystem capabilities](../../crates/phc-vm/src/filesystem.rs), [filesystem extension](../../crates/phc-ext/src/fs.rs), [extension regressions](../../crates/phc-ext/src/tests.rs) | `cargo test -p phc-vm filesystem --locked`; `cargo test -p phc-ext sandbox_blocks_traversal_reads --locked`; source/alias tests in server suite. |
| E05 | [Router](../../crates/phc-server/src/router.rs), [FastCGI](../../crates/phc-server/src/fastcgi.rs), [loopback e2e](../../crates/phc-server/tests/e2e.rs) | `cargo test -p phc-server --locked`; malicious SCRIPT_FILENAME, hidden/source paths, strict parameter/sequence tests. |
| E06 | [Server policy defaults](../../crates/phc-server/src/config.rs), [environment lookup](../../crates/phc-ext/src/fs.rs), [runtime information](../../crates/phc-ext/src/http.rs), [new isolation tests](../../crates/phc-ext/tests/security.rs) | `cargo test -p phc-ext --test security --locked`; server e2e defaults; `network_denied_by_sandbox`. |
| E07 | [Session implementation](../../crates/phc-ext/src/session.rs), [session state/cookies](../../crates/phc-vm/src/sapi.rs), [extension tests](../../crates/phc-ext/src/tests.rs) | `cargo test -p phc-ext session --locked`; `cargo test -p phc-server --test e2e session --locked`; test strict IDs, failures, concurrency, atomic transitions. |
| E08 | [Limits](../../crates/phc-vm/src/sapi.rs), [deserializer](../../crates/phc-ext/src/serialize.rs), [dispatch](../../crates/phc-server/src/app.rs), [metrics](../../crates/phc-server/src/metrics.rs) | Extension security tests plus server e2e/hardening tests; generic error responses, bounded buffers/admission, stack-budget decode. |
| E09 | [XML](../../crates/phc-ext/src/xml.rs), [decompression](../../crates/phc-ext/src/zlib.rs), [database gates](../../crates/phc-ext/src/pdo.rs), [driver](../../crates/phc-ext/src/pdo_driver.rs), [disposable PG/TLS](../../scripts/test-postgres.sh) | `cargo test -p phc-ext --locked`; XML/decompression security unit tests; `scripts/test-postgres.sh` for ignored live tests (separate evidence required). |
| E10 | [Cargo.lock](../../Cargo.lock), [deny policy](../../deny.toml), [dependency notes](../dependencies.md) | `cargo audit` (0.22.2); `cargo deny --locked check` (0.20.2); fresh advisory DB required. |
| E11 | [CI](../../.github/workflows/ci.yml), [local gate command](../../scripts/security-check.sh), [compiler pin](../../rust-toolchain.toml) | Minimum/stable fmt/clippy/test/build, differential PHP, disposable PG/TLS, dependency and redacted secret jobs; weekly/manual trigger. Configured jobs are not proof of a successful hosted run. |
| E12 | [Syntax mutations](../../crates/phc-syntax/tests/security_fuzz.rs), [protocol/path mutations](../../crates/phc-server/tests/security_fuzz.rs) | `cargo test -p phc-syntax -p phc-server --test security_fuzz --locked`: 2,560 syntax mutations, 3,072 parameter mutations, 1,331 path combinations; no coverage feedback. |
| E13 | [Roadmap](../../ROADMAP.md) | Maintain public roadmap and release checklist records. Independent approval/signatures are external evidence. |
| E14 | [Public reporting policy](../../SECURITY.md), [engineering procedures](development.md), [operations](../operations.md) | Review procedures; verify hosting private reporting, response ownership, release artifacts and retention separately. No released artifact/provenance was established here. |

## Verification record

See [local verification results](verification.md) for exact outcomes and limitations.
Local checks use Rust 1.88.0 and an isolated build directory; they do not adopt results
from the user's concurrent regression run. No production targets or databases are used.

An assurance evidence bundle should retain: reviewed revision plus source manifest,
compiler/runner/scanner versions, advisory DB revision/date, commands with exit status,
sanitised test summary, CI run URL, artifact digest and reviewer approval. Store raw
logs and private governance evidence under appropriate access/retention controls outside
this repository. Do not export environment dumps, DSNs, cookies or private plans.

The [final source inventory](source-inventory-2026-10-25.json) records public source,
configuration and progress hashes after this assessment. It is an unsigned inventory
of a mutable tree, not a build attestation or a claim that earlier commands tested
every final byte.


## Follow-up evidence additions

- [Follow-up results and changed-file index](followup.md): source snapshots, ignored-test
  investigation, exact commands/results and retained release blockers.
- Session capped-reader/atomic-write/lock tests in `session.rs`, and storage, native file
  denial, media, YAML and XML regressions in `crates/phc-ext/tests/security.rs`.
- [Guided targets and instructions](../../fuzz/README.md), [bounded runner](../../scripts/fuzz-security.sh),
  [fuzz CI](../../.github/workflows/fuzz.yml), and separate locked fuzz graph.
- [Local bundle builder](../../scripts/release-build.sh), [SPDX/signature verifier](../../scripts/release-evidence.py),
  [negative verification tests](../../scripts/tests/test_release_evidence.py), and
  [manual release workflow](../../.github/workflows/release-evidence.yml).
- [.gitleaks.toml](../../.gitleaks.toml) extends default rules with one rule-specific
  AND condition: public inventory path plus exact SHA-256-entry line. Other values
  remain scanned; a synthetic non-hash credential was tested separately.

These additions supersede initial gap descriptions where explicitly closed in the register.
Initial command results remain historical. No remote settings or organisational operating
evidence is inferred from local runs or workflow configuration.


The [verified input inventories](verified-inputs-2026-10-25.json) record the source
snapshots actually used by follow-up checks, separate from the unsigned inventory of
the latest mutable working tree. Use the snapshot labels when assessing a claim; a
later source hash alone never upgrades an earlier execution result.

The [latest unsigned working-tree inventory](source-inventory-2026-10-25-2.json) is
separate from the tested-input records and includes later unverified incoming changes.


## 2026-10-26 integration handover

The [source inventory](source-inventory-2026-10-26.json) records Git-visible
file hashes and runtime inputs without fixture secrets. Final minimum lint and
workspace/reference tests pass; installed-stable lint has five recorded findings.
The isolated FastCGI ASan startup failure is unresolved. Earlier prerequisite,
native stress, fuzz and signed-bundle results retain their original snapshot
boundaries and are not silently rebound to this worktree.
