# Local security verification — 2026-10-25

Scope: working tree described in [evidence.md](evidence.md), including concurrent
compatibility changes. Results describe the source each command compiled at execution
time; the tree was not frozen. A later manifest is an inventory, not retroactive
proof that every command tested those exact bytes. Revalidate the final merge/release
revision, particularly if concurrent edits continue. Rust 1.88.0 (`6b00bc388`); cargo 1.88.0 (`873a06493`). Builds use
separate temporary target directories with two compiler jobs. Logs remain local and
are not copied wholesale into this potentially public repository.

| Check / exact command (target directory omitted) | Outcome | Limits |
|---|---|---|
| `cargo test --workspace --locked --offline` | PASS: 190 passed, 0 failed, 6 ignored across 17 reported suites, including doc-test suites. | Includes all five security correction areas and mutation smoke. Five database tests and one live PHP CLI check were ignored. A subsequent XML strict-document check is listed separately below. |
| `cargo test -p phc-ext xml::security_tests --locked --offline` | PASS (0): 2 XML security tests passed. | Final XML-only rerun after rejecting incomplete/multiple-root documents. |
| `cargo fmt --all -- --check` | PASS after mechanical formatting corrections. | Initial working-tree check found formatting drift; no formatting gate was weakened. |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | FAIL (101): six findings in concurrent VM compatibility code. | Needless generic borrows in builtins/trait handling, needless argument borrows in expressions/reflection, closure argument count, and nonminimal boolean in references. No lint suppression added. |
| `cargo clippy -p phc-ext -p phc-server -p phc-syntax --all-targets --locked --offline --no-deps -- -D warnings` | FAIL (101): four findings in extension compatibility code. | Two collapsible filter conditions, backtrace loop counter, and session string conversion. This does not establish a clean server/security-only clippy gate. |
| `cargo audit` with cargo-audit 0.22.2 | PASS (0) after XML upgrade; one unmaintained warning for unsafe-libyaml 0.2.11 (RUSTSEC-2024-0449). | Fresh DB revision `21d909e4c8bd4e14c7aea58bf980c881a0053ab1`, 1,352 advisories; 319 locked dependencies. A pass is not proof of safe dependencies. |
| `cargo deny --locked check` with cargo-deny 0.20.2 | PASS (0): advisories, bans, licenses, sources. | Duplicate-version/unmatched-allowance warnings remain. BSL-1.0 explicitly reviewed for xxhash-rust; no blanket advisory exceptions. |
| Pinned CI gitleaks container, `git /repo --redact --no-banner`, network disabled and 256 MiB cap | PASS (0). | Git-history scan; it does not scan uncommitted additions. Selected working-tree source/configuration scan is separate below. |
| Same pinned gitleaks container, `stdin --redact --no-banner`, fed files from the source-manifest allowlist | PASS (0). | Includes uncommitted source/security documents; excludes private planning/environment inputs. It is not a scan of ignored deployment data. |
| `python3 scripts/verify-reference.py` | PASS: 33 reference fixtures passed; 1 skipped. | Requires installed PHP. Skipped fixture has database prerequisites; does not replace live PostgreSQL/TLS checks. |
| `cargo build --release -p phc-cli --locked --offline` | PASS (0): optimised CLI build completed; `phc --version` reported 0.1.0. | Local compile only; not a published artifact, reproducible-build proof or provenance attestation. |
| `bash -n scripts/security-check.sh`; `python3 scripts/security-evidence.py` with JSON parsing | PASS. | Evidence command inventories hashes; it does not execute checks or expose environment values. |
| Markdown local-link validation and scoped `git diff --check` | PASS: no broken local links or scoped diff whitespace errors. | Covers new security documents and changed files, not arbitrary ignored inputs. |

Initial dependency checks failed on quick-xml 0.37.5 (RUSTSEC-2026-0194 and -0195) and
the missing BSL-1.0 allowance for xxhash-rust. Upgrade to 0.41.0 removes both advisory
matches. PHC's plain Reader uses the duplicate-attribute path relevant to -0194; it
does not use NsReader's affected namespace-resolver path in -0195. See
[RustSec -0194](https://rustsec.org/advisories/RUSTSEC-2026-0194) and
[RustSec -0195](https://rustsec.org/advisories/RUSTSEC-2026-0195).

## Checks not established

No successful hosted CI run, stable-compiler lane, branch-protection/settings export,
private-reporting-channel test, live PostgreSQL/TLS run, sustained coverage-guided
fuzzing campaign, dedicated security dataflow analysis, penetration test, published
release/SBOM/provenance verification, incident exercise or organisational audit was
established by this session. These are gaps, not implicit passes. The separate background
regression run is not used as evidence here.

At the initial baseline the strict clippy gate blocked an all-green result. The follow-up
below supersedes that lint status; the original command outcomes remain historical.

## Local release artifact

The isolated Linux release binary compiled successfully with the locked graph. A
CLI execution smoke (`phc run -r 'echo "security-smoke";'`) is recorded separately
from the earlier workspace test run. Its SHA-256 digest is
`6ace871bba4797480cd60a357ef616ceea20aae689517132f38b59195eccc39b`. This identifies a local build only; no artifact was published or attested.


## Remediation follow-up — 2026-10-25

See [followup.md](followup.md) for changes, named regressions, six ignored-test prerequisites,
14-item triage and exact touched-file list. No prior outcome was silently promoted to a
new-source pass. Runtime/test snapshots allowed independent verification while compatibility
changes continued in the shared tree.

| Command | Observed result | Evidence boundary |
|---|---|---|
| `cargo test --workspace --locked --offline` on final snapshot 2 | PASS: 214 passed, 0 failed, 6 ignored | Snapshot file hashes retained locally; subsequent shared-tree edits checked separately. |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | PASS on 1.88.0 | Four per-function argument-count exceptions; no blanket waiver. |
| `cargo +stable clippy --workspace --all-targets --locked --offline -- -D warnings` | PASS on installed stable 1.97.1 | Hosted floating-stable lane still needs its own run; not a claim about untested future compilers. |
| `scripts/test-postgres.sh` | PASS: 5 prerequisite tests, 45 reference fixtures, no skipped database fixture | Disposable loopback PostgreSQL/TLS only. Initial TLS case failed before reaching query; setup was separated without raising its query deadline. |
| `cargo test -p phc-cli --test cli --locked --offline -- --include-ignored` | PASS: 7 tests | Includes the PHP-reference test and cross-process session test. |
| `python3 scripts/verify-reference.py` without DB variables | PASS: 44 passed, 1 skipped | Separate run from the harness that supplied DB prerequisites. |
| `scripts/fuzz-security.sh` with PHC_FUZZ_SECONDS=10 | PASS: three ASan/libFuzzer targets; 11 seconds measured each | Snapshot 1; seed 424242, executions and feedback in followup.md. No source-line coverage percentage claimed. |
| cargo-audit 0.22.2 / cargo-deny 0.20.2, production lock | PASS; YAML maintenance warning retained | Advisory DB revision `21d909e4c8bd4e14c7aea58bf980c881a0053ab1`. |
| Same scanners on `fuzz/Cargo.lock` | PASS after tooling manifest/license corrections | PHC path dependency versions explicit; exact libfuzzer-sys NCSA decision documented; no advisory ignore. |
| `python3 -m unittest discover -s scripts/tests` | PASS: 6 tests | Synthetic keys; valid, tampered, unsigned, wrong-key, traversal, extra-file and symlink cases. |
| Pinned gitleaks v8.24.3, all git-visible files | PASS after path+line-specific inventory hash handling | Two source hashes initially matched generic-api-key. Synthetic non-hash credential still detected; no actual credential was identified. |
| Local snapshot-1 signed bundle verification | PASS | Explicit agent public key; local namespace signature, not release approval or published provenance. |

The additional integrated test run and final snapshot-2 release build initially exhausted
the 16 GiB temporary filesystem. Only this session's derived caches were moved to the
ignored workspace build area, then affected commands were rerun. This was an environment
capacity failure, not a passing test or a product regression; final retry outcomes are
recorded in the final follow-up update below. Earlier completed evidence remains distinct.

Independent reproducibility, provider-plan support/protected hosted attestation execution,
consumer verification of hosted identity/digest, repository settings and organisational
controls remain unverified. R13 remains a product release blocker even when tests pass.


### Final follow-up update

- Coherent snapshot 3 retry: 216 workspace tests passed, 6 ordinary ignores; all five
  PostgreSQL/TLS prerequisites and the PHP-dependent CLI prerequisite passed separately.
  CLI target: 7 passed. Database-enabled reference corpus: 47 passed, 0 skipped.
- Strict clippy passed on 1.88.0 and installed stable 1.97.1 for the coherent snapshot.
- Snapshot 3 initially contained an in-flight interface-order assertion contrary to PHP.
  PHP CLI and the current shared assertion confirmed B,A; correcting only that isolated
  assertion produced the complete passing retry. No runtime relaxation was made.
- The live-tree mixed attempt had passed 215 unit/integration tests but failed rustdoc
  compilation during concurrent helper visibility edits; it is **not** recorded as a pass.
- The snapshot-2 locked optimised build passed after moving derived caches off the full
  temporary filesystem. Its 273-package resolved SPDX inventory, project licenses, source
  hashes, signed manifest and complete checksums were verified with the explicit agent
  public key. CLI version and execution smoke passed. No remote attestation was published.
- Six synthetic release-verification tests passed, including rejection of symlink directories.
- Later live-tree trait/reflection/contract edits remain outside the tested snapshot and
  require final integration checks before committing. See the [input inventories](verified-inputs-2026-10-25.json).

R04/R05 and the captured R14 lint findings are scoped closures. R13 remains high-priority
and release-blocking. Hosted distribution/permissions, independent rebuild comparison
and organisational ISMS controls remain open. Changes are uncommitted.
