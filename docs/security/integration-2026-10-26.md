# Experimental source integration — 2026-10-26

The experimental runtime checkpoint is curated in signed commit `5fa4f26`, followed
by the PostgreSQL admission correction in `f951864`. Both signatures verify as
NDX Agent <agents@ndx.video>. The [committed input inventory](source-inventory-2026-10-26-2.json)
identifies the exact runtime/test/tool bytes. Documentation changes are outside its
build-input scope. Final committed-source checks completed successfully; their results are recorded below.

## Scope and review

The checkpoint includes the required new VM/extension modules, timezone data,
paired PHP/oracle fixtures, locked dependencies, disposable application fixture
foundations and experimental security tooling. The runtime changes overlap and
are integrated as one buildable checkpoint.

Declaring-class private slots were reviewed through scoped reads/writes, aliases,
cloning, hydration, reflection, serialization and public encoders. The differential
fixture covers parent/child private fields, typed aliases, cloned references,
public-only encoders and denied encoded-name access. Broader ReflectionProperty,
`__sleep`, legacy cache and inheritance edges remain limited in the
[compatibility contract](../compatibility.md).

SQLite callback dispatch moves the isolate on its dedicated PHP thread and rejects
same-connection re-entry while restoring the connection/error state. The bundled
SQLite 3.51.3 version and dependency license files were inspected. YAML charges
scanner input and expanded values; image metadata uses fixed headers. These guards
do not close R13 whole-process resource assurance. No project unsafe Rust or broader
sandbox defaults were introduced.

The five private-property lint fixes were already present at resumption. Hosted
floating stable exposed a further issue: Rust 1.99.1 deprecates `fetch_update`.
The correction uses a compare-exchange retry loop compatible with Rust 1.88,
preserving the ordering, 64-slot cap and SQLSTATE 08004 failure. A contention
regression checks competing admissions and slot reuse.

## Local final verification

The final runtime revision is `f95186461070f4dceeaf4dc3013eb182b9b16dfe`.
The full revision in the linked inventory is authoritative. Checks use a detached
clean source checkout, two compiler jobs and a separate final build directory.
Python bytecode output is disabled to keep the checkout clean. These are local
source checks, not an independent reproducibility comparison or binary attestation.

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| Strict workspace/all-target Clippy, Rust 1.88.0 | PASS |
| Same lint, installed stable 1.97.1 | PASS |
| Same lint, explicit hosted compiler 1.99.1 | PASS |
| `cargo test --workspace --locked` | PASS: 230 passed, zero failed, six ordinary ignores |
| Explicit PostgreSQL capacity contention regression | PASS: one matching test executed |
| CLI tests with `--include-ignored` | PASS: seven passed, no ignores |
| Disposable PostgreSQL/TLS tests and strict corpus/oracles | PASS: five tests, 60 corpus cases and 60 PHP oracles; zero skips |
| Python tooling tests | PASS: 12 tests |
| Locked release build and release corpus | PASS: release built; 59 cases pass, one PostgreSQL prerequisite skip covered by the strict database lane |
| Eight native subprocess resource adapters | PASS: all eight adapters match expected results under explicit Linux bounds |
| cargo-audit 0.22.2, production and fuzz lockfiles | PASS |
| cargo-deny 0.20.2, both dependency graphs | PASS; existing duplicate/license-policy warnings retained |
| Redacted final content/history scans | PASS; non-hash credential negative control remains detectable |

The initial `5fa4f26` clean checkout passed 229 workspace tests, all seven CLI
tests, five PostgreSQL/TLS tests, all 60 database-enabled corpus cases and PHP
oracles, 12 Python tests, release build and eight native adapters. Those results
are kept separate from the final admission correction. An early filtered attempt
against a shared older test binary ran zero matching tests; it is excluded from
the new regression's evidence.

The final binary SHA-256 is `008eeb9135729c0d4d51f324c1b178a3448979246b0773df59aeacca05bd002a`.
Hosted CI for the runtime revision also passed (run 40311538920): both Rust lanes,
PostgreSQL, dependencies and secrets. The documentation follow-up has identical
manifested build inputs and receives its own PR checks.

Raw logs and command/exit summaries remain in ignored `target/integration-009/`.
The final build binary is separate from the application fixture executable. The
earlier executable was rebuilt during initial verification; existing fixture
processes were not restarted, so their previous served-source records still apply.

## Integration and remaining gates

Hosted CI and a second maintainer review are required before merge under the
[security engineering procedure](development.md). The PR tracks those outcomes
separately; this local record does not assert approval or enforced branch protection.
The branch metadata reported `protected: false` and required-status-check enforcement
off with no contexts. The effective-rules response exposed repository visibility
rules, while the administration-only classic protection endpoint returned 404.
Enforced review/check protection therefore remains an R09 follow-up; the project
review procedure still applies before merge.

The scheduled/manual fuzz workflow is separate from ordinary PR CI. Its latest
isolated campaign aborted on the unclassified SQLite `aiOff` ASan ODR report after
the parser target; later targets were not reached. No ODR suppression or successful
current-source guided campaign is claimed. R06, R13, release provenance/rebuild
assurance and external governance/deployment gates remain open.

Drupal still needs `password_algos()` and real installer/login/content/restart
acceptance, including its separate PostgreSQL 16 flow. WordPress still needs real
`mysqli` support and PHC acceptance on MariaDB and fresh MySQL. The separate native
reference success is retained as a reference result.

The original staged patch remains byte-identical; `.gitignore`, the earlier staged
platform plan and separate review drafts remain outside these commits. Application
data, cookies, credentials and owned processes were preserved. Two uncommitted old
handovers were sanitized before inclusion to remove an unrelated network address.
