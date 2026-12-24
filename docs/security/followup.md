# Security remediation and verification follow-up

2026-10-25. Continuation of the existing readiness assessment and R01–R14 register.
No commit, tag, public release or hosted attestation was created. The product remains
experimental; no certification, attestation or complete compliance claim is made.

## Implemented changes

- Fixed minimum/stable clippy borrow, boolean, loop and conditional findings while retaining
  PHP evaluation order. Kept four function-local argument-count exceptions listed below.
- Capped session payload reads/writes at 16 MiB and a remaining-memory share; reject
  oversized/sparse/growing streams and symlink/non-regular input. Serialization checks
  output/key budgets before expansion; failed oversized persistence preserves prior data.
- Native SessionHandler methods now share stable sidecar locking, reusing a lock only
  when it belongs to the executing PHP thread. This covers normal start/regeneration
  and direct method calls; standalone multi-call transactions are not implicitly atomic.
- Checked image dimensions/allocations before create/decode/resize and reserved crop
  allocations. Metadata-only getimagesize avoids decoding pixels.
- Added YAML visitor depth/node/byte budgets before Value construction, including alias
  expansion; bounded emission and tagged-object cycles. Reject multiple documents.
- Added XML tree node/depth/copy bounds and self-append rejection. Corrected the old
  threat description: owned XmlNode values do not form a cyclic Rust object graph.
- Added ASan/libFuzzer targets for syntax, FastCGI parameters and fixed native adapters,
  pinned toolchain/tool/runtime, seeds, bounded runner and scheduled/manual corpus retention.
- Added resolved SPDX/checksum/notice bundle generation, local SSH signing and explicit-key
  verification, including tampering, unsigned/wrong-key, traversal, extra-file and symlink
  rejection tests. Added a pinned manual main-only manifest-attestation workflow.
- Added a narrowly scoped secret-scan exception for public inventory hash entries. The two
  original matches were SHA-256 values, not credentials. Default rules remain enabled;
  a synthetic non-hash credential in the same inventory path remains detectable.

## Verification and evidence boundary

Runtime/test sources were copied to independent local snapshots because compatibility
work continued in the shared tree. Snapshot 1 supported the guided campaigns; snapshot 2
included stable-lint cleanup and PostgreSQL test-fixture setup. File inventories and
command logs remain local; public summaries and hashes are linked from evidence.md.
Later concurrent changes are checked separately and are not silently attributed to
those snapshots. Snapshot 3 integrated the incoming compatibility changes. Its first
VM assertion expected an interface order contrary to PHP; PHP CLI and the current shared
test confirmed B,A. The isolated assertion was aligned to that reference, without changing
the runtime. The complete retry and both strict compiler checks passed. A reviewed immutable merge/release revision still needs its own gates.

| Check | Observed follow-up result | Scope / limitation |
|---|---|---|
| Final coherent snapshot 3 workspace tests | 216 passed, 0 failed, 6 intentionally ignored | All six prerequisites were exercised separately below; later incoming runtime/fixture edits require a final integration gate before committing. |
| Strict clippy | PASS on Rust 1.88.0 and 1.97.1 | No blanket suppression; see per-function exceptions. |
| Disposable PostgreSQL/TLS | 5 passed, 0 failed, 0 ignored | Fresh disposable loopback database; actual query cancellation and certificate checks. |
| CLI with `--include-ignored` | 7 passed, 0 failed | Includes the PHP-reference prerequisite and cross-process session test. |
| Final reference corpus | 47 passed, 0 skipped with disposable database | Earlier snapshot-2 results were 45/0 with DB and 44/1 without it; incoming fixtures explain the additional cases. |
| Release verifier tests | 6 passed | Synthetic signing keys only; negative tests deliberately produce verification failures. |
| Production audit/deny | PASS; unsafe-libyaml maintenance warning retained | Scanner versions 0.22.2 / 0.20.2; no vulnerability ignore. |
| Separate fuzz audit/deny | PASS after explicit metadata/license policy correction | Exact-version NCSA tooling exception; production license allowlist unchanged. |
| Whole git-visible tree secret scan | PASS after resolving two inventory false positives | Tracked/untracked files scanned; ignored deployment data excluded. No absence-of-all-secrets guarantee. |
| Local release bundle | Snapshot-2 optimised build, signed complete manifest and explicit-key verification passed; version/execution smoke passed | 273 resolved Cargo packages inventoried; this bundle predates later compatibility edits, is dirty-source evidence, and is not an authorised release. |

### Guided campaign results

Nightly-2026-10-24, cargo-fuzz 0.13.1, libfuzzer-sys 0.4.10, seed 424242,
10-second configured budgets (11-second measured completion), ASan, no observed crash:

| Target | Executions | Final `cov` / `ft` | Reported RSS |
|---|---:|---:|---:|
| php_parser | 7,341 | 1,372 / 2,897 | 122 MiB |
| fastcgi_params | 221,362 | 263 / 914 | 329 MiB |
| native_inputs | 243 | 6,738 / 8,497 | 400 MiB |

These feedback counts are not line-coverage percentages or exhaustive testing. Sustained
campaigns, transport framing, HTTP/2 and multipart coverage remain R06. Tool RSS limits
are watchdog controls, not an allocator or cgroup guarantee.

## Six ignored tests

| Test | Why ignored in ordinary workspace runs | Required evidence |
|---|---|---|
| `compat_pdo_pgsql` | Needs disposable database DSN/user/password | Executed by `scripts/test-postgres.sh`; fails if prerequisites are absent. |
| `pg_pool_reuses_without_leaking_state` | Same database prerequisites; checks reset of transactions, temporary tables and advisory locks | Same strict harness; passed. |
| `pg_query_observes_request_deadline` | Needs real PostgreSQL query cancellation | Same harness; passed with the original 500 ms query budget. |
| `pg_tls_verify_full` | Needs disposable CA, certificate/hostname and wrong-CA fixtures | Same harness; passed. |
| `pg_tls_queries_observe_deadlines_and_disconnects` | Needs PostgreSQL TLS plus cancellation/disconnect setup | Initial attempt ended before the slow query. Fixture now establishes a pooled connection before starting the unchanged query/disconnect budget; fresh TLS verification remains a separate test. Final 5-test run passed. |
| `reference_generation_resolves_relative_fixture_paths` | Needs the PHP reference executable | `cargo test -p phc-cli --test cli --locked -- --include-ignored`; passed. |

The ignores remain explicit so ordinary tests cannot consume arbitrary live databases.
The strict disposable harness now honours CARGO_TARGET_DIR when invoking the CLI.
No production restriction or runtime timeout was increased to make the tests pass.

## Individually justified lint exceptions

All are `clippy::too_many_arguments`, scoped to one function:

| Function | Reason |
|---|---|
| `RequestIsolate::create_closure` in expr.rs | Mirrors PHP closure syntax metadata; keeping each field explicit preserves the existing interpreter contract. |
| `RequestIsolate::coerce_param` in call.rs | PHP-compatible TypeError messages need argument identity, strictness and call-site metadata. |
| `App::run_php` in app.rs | Validated route metadata plus request ownership, admission and deadline. Existing exception retained. |
| `perform` in net.rs | Explicit HTTP adapter options plus host resource budget. Existing exception retained. |

The other findings were mechanical style issues, not reasons to alter PHP semantics.
There is no crate/workspace-wide lint waiver. New compiler findings must be addressed
or individually reviewed; these exceptions do not waive security review.

## Remediation disposition and release blockers

New scoped closures: **R04, R05, R14**. Earlier scoped closures **R01, R02, R03, R12**
remain supported. The vulnerable XML dependency portion of **R10** is corrected; YAML
maintenance remains open. **R06** and **R08** now have implementations and local evidence,
with remaining verification gaps explicitly retained.

**R13 remains a high-priority product release blocker.** Image decoder scratch allocation
limits are best-effort and YAML still buffers events before the bounded visitor. The new
checks reduce specific risks; they do not prove hard process allocation/deadline bounds.
Close this only with stricter backend guarantees or adequate bounded platform stress
validation and accountable risk treatment. OS process limits remain mandatory.

**R08/R09 remain distribution/operating gates:** independently compare clean builds and
verify the protected hosted attestation/consumer flow, repository reviews/required checks,
private reporting and permissions. Existing signature/SBOM tooling alone is insufficient.
The hosted attestation job requires provider/plan support; it was not executed here.

**R07 is a deployment prerequisite:** broad opt-in egress and cooperative native work
require an appropriate firewall, OS quotas and supervisor. No implicit risk acceptance
was recorded. **R11 remains organisational:** scope, owners, SoA, access/people/supplier
controls, incident/continuity exercises, internal audit, management review and operating
records belong to NDX's appropriately scoped organisation/service, outside this public
repository. Suggested roles in the register are not appointed individuals.

## Working tree and commit readiness

The initial 156 uncommitted files were preserved in a local baseline. Inventory/privacy
checks covered the whole git-visible tree; semantic review concentrated on the security
paths and incoming overlapping changes. Existing compatibility work and staged content
were retained. No source-control mutation or commit was performed.

The exact follow-up file list appears below. A file can also contain earlier/concurrent
changes; listing it does not claim exclusive authorship. The mixed working tree is not
ready for a blanket commit. Review/stage the intended changes explicitly after integration
gates and resolve publication/release blockers as appropriate. No commit is authorised.


## Final verification scope

The [verified input inventories](verified-inputs-2026-10-25.json) distinguish the three
source snapshots. The final coherent retry passed **216 tests**, both strict local clippy
versions, **5** disposable PostgreSQL/TLS checks, **7** CLI checks including the PHP
prerequisite, and **47** database-enabled reference fixtures. The local snapshot-2
bundle's explicit-key signature, full checksums, version and execution smoke passed.
Its binary SHA-256 is `89fb5c09d292bb1c2a3bee926386fc8c78a8ef29911d37ebfc5022f916f2490b`.
It is a local dirty-source evidence bundle, not a distributable release approval.

Later shared-tree changes to reflection/contract/trait compatibility and their fixture
were detected after snapshot 3. They are preserved and are not silently covered by
the earlier successful checks. A current reviewed revision must pass integration gates
before any commit/release decision. This is an additional commit-readiness limitation,
not a reason to discard other work or claim a failing live-tree attempt passed.


## Exact files touched in this follow-up

- [`.github/workflows/ci.yml`](../../.github/workflows/ci.yml)
- [`.github/workflows/fuzz.yml`](../../.github/workflows/fuzz.yml)
- [`.github/workflows/release-evidence.yml`](../../.github/workflows/release-evidence.yml)
- [`.gitignore`](../../.gitignore)
- [`.gitleaks.toml`](../../.gitleaks.toml)
- [`ROADMAP.md`](../../ROADMAP.md)
- [`SECURITY.md`](../../SECURITY.md)
- [`crates/phc-ext/src/gd.rs`](../../crates/phc-ext/src/gd.rs)
- [`crates/phc-ext/src/http.rs`](../../crates/phc-ext/src/http.rs)
- [`crates/phc-ext/src/serialize.rs`](../../crates/phc-ext/src/serialize.rs)
- [`crates/phc-ext/src/session.rs`](../../crates/phc-ext/src/session.rs)
- [`crates/phc-ext/src/tests.rs`](../../crates/phc-ext/src/tests.rs)
- [`crates/phc-ext/src/xml.rs`](../../crates/phc-ext/src/xml.rs)
- [`crates/phc-ext/src/yaml.rs`](../../crates/phc-ext/src/yaml.rs)
- [`crates/phc-ext/tests/security.rs`](../../crates/phc-ext/tests/security.rs)
- [`crates/phc-vm/src/builtins.rs`](../../crates/phc-vm/src/builtins.rs)
- [`crates/phc-vm/src/call.rs`](../../crates/phc-vm/src/call.rs)
- [`crates/phc-vm/src/eval.rs`](../../crates/phc-vm/src/eval.rs)
- [`crates/phc-vm/src/exec.rs`](../../crates/phc-vm/src/exec.rs)
- [`crates/phc-vm/src/expr.rs`](../../crates/phc-vm/src/expr.rs)
- [`crates/phc-vm/src/references.rs`](../../crates/phc-vm/src/references.rs)
- [`crates/phc-vm/src/reflection.rs`](../../crates/phc-vm/src/reflection.rs)
- [`docs/dependencies.md`](../dependencies.md)
- [`docs/operations.md`](../operations.md)
- [`docs/security/architecture.md`](architecture.md)
- [`docs/security/controls.md`](controls.md)
- [`docs/security/development.md`](development.md)
- [`docs/security/evidence.md`](evidence.md)
- [`docs/security/followup.md`](followup.md)
- [`docs/security/readiness.md`](readiness.md)
- [`docs/security/remediation.md`](remediation.md)
- [`docs/security/source-inventory-2026-10-25-2.json`](source-inventory-2026-10-25-2.json)
- [`docs/security/verification.md`](verification.md)
- [`docs/security/verified-inputs-2026-10-25.json`](verified-inputs-2026-10-25.json)
- [`fuzz/.gitignore`](../../fuzz/.gitignore)
- [`fuzz/Cargo.lock`](../../fuzz/Cargo.lock)
- [`fuzz/Cargo.toml`](../../fuzz/Cargo.toml)
- [`fuzz/README.md`](../../fuzz/README.md)
- [`fuzz/deny.exceptions.toml`](../../fuzz/deny.exceptions.toml)
- [`fuzz/fuzz_targets/fastcgi_params.rs`](../../fuzz/fuzz_targets/fastcgi_params.rs)
- [`fuzz/fuzz_targets/native_inputs.rs`](../../fuzz/fuzz_targets/native_inputs.rs)
- [`fuzz/fuzz_targets/php_parser.rs`](../../fuzz/fuzz_targets/php_parser.rs)
- [`fuzz/seeds/fastcgi_params/uri`](../../fuzz/seeds/fastcgi_params/uri)
- [`fuzz/seeds/native_inputs/gzip`](../../fuzz/seeds/native_inputs/gzip)
- [`fuzz/seeds/native_inputs/image`](../../fuzz/seeds/native_inputs/image)
- [`fuzz/seeds/native_inputs/serialize`](../../fuzz/seeds/native_inputs/serialize)
- [`fuzz/seeds/native_inputs/xml`](../../fuzz/seeds/native_inputs/xml)
- [`fuzz/seeds/native_inputs/yaml`](../../fuzz/seeds/native_inputs/yaml)
- [`fuzz/seeds/php_parser/basic`](../../fuzz/seeds/php_parser/basic)
- [`scripts/fuzz-security.sh`](../../scripts/fuzz-security.sh)
- [`scripts/release-build.sh`](../../scripts/release-build.sh)
- [`scripts/release-evidence.py`](../../scripts/release-evidence.py)
- [`scripts/security-check.sh`](../../scripts/security-check.sh)
- [`scripts/security-evidence.py`](../../scripts/security-evidence.py)
- [`scripts/test-postgres.sh`](../../scripts/test-postgres.sh)
- [`scripts/tests/test_release_evidence.py`](../../scripts/tests/test_release_evidence.py)
