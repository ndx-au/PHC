# Dependency checks

The locked graph is checked with cargo-audit 0.22.2 and cargo-deny 0.20.2. Older
cargo-deny 0.18.4 cannot parse current CVSS4 advisory entries and must not be used as
a substitute for a successful scan. `deny.toml` rejects unknown registries/git
sources and wildcard dependency versions. Duplicate versions are visible warnings;
they are not blanket source or vulnerability exceptions.

The explicit license allowlist includes the webpki-roots CDLA-Permissive-2.0 data
license and the cap-primitives Windows dependency's Apache-2.0 WITH LLVM-exception,
alongside the common permissive Rust dependency licenses. Review upstream license
texts and notices in the exact locked packages before redistribution. A policy pass
is an automated inventory check, not a legal opinion or proof that dependencies
contain no unsafe/native code. Both project license texts must accompany releases.

The `xxhash-rust` dependency uses BSL-1.0 (Boost Software License 1.0),
explicitly allowed after inspecting its bundled license. Preserve required notices
when redistributing source. This addition does not waive other license checks.
YAML now uses `saphyr` / `saphyr-parser` =0.3.1 (MIT OR Apache-2.0), with
encoding autodetection disabled. The event API and scalar/emitter sources were
reviewed from the downloaded registry packages and [upstream](https://github.com/saphyr-rs/saphyr).
The old separate parser repository was archived after consolidation into that
monorepo; it is not the current source. Neither `serde_yaml` nor `unsafe-libyaml`
remains in the production graph. `ordered-float` is locked to 5.3.0 for Rust 1.89;
5.5.1 requires Rust 1.90. Keep the minimum-toolchain check when updating the lock.
The scanner can look ahead through flow collections; the PHC adapter therefore
charges input before parsing, as well as nodes/bytes/depth and alias copies.
These conservative limits do not establish a hard process allocator quota.

Coverage-guided tooling has its own `fuzz/Cargo.lock`. Audit and deny that graph too.
The tool package declares the project license and explicit versions for PHC path
packages. `fuzz/deny.exceptions.toml` permits NCSA only for libfuzzer-sys =0.4.10,
whose packaged Cargo.toml/README declare that additional permissive license. This
is a tooling license decision, not an advisory ignore or a production-wide allowance.
Preserve the fuzzer's upstream notices if redistributing it; it is outside the PHC
runtime release bundle. The resolved SPDX release inventory includes Cargo build/dev
packages and registry archive checksums; it does not prove dependency authorship or
fully enumerate bundled native components.


SQLite is pinned through rusqlite =0.41.0 / libsqlite3-sys ≥0.39 (bundled SQLite
≥3.54.0) to clear [RUSTSEC-2026-0459](https://rustsec.org/advisories/RUSTSEC-2026-0459)
(CVE-2026-119375). Statement caching is retained and unused default WebAssembly
features stay disabled. The wrapper declares Rust 1.89, which is now the workspace
minimum. Hooks, PHP callbacks and authorizer remain explicit regression gates.
Cargo vulnerability scans do not replace review of bundled C components. Native
SQLite remains outside the workspace unsafe-code prohibition; no hostile overflow
payload is needed to verify the library version and ordinary function behaviour.


Timezone country/identifier data is derived from public-domain IANA tzdb 2025b
zone.tab, matching tz-rs's embedded rules. The small bundled table records the
upstream URL and complete-file hash; a test requires review when the rules version
changes. No request reads ambient host timezone files.

## Maintenance audit, 2026-11-20 (updated after `time` + `tz-rs` migration)

The original lockfile scan reported four maintenance advisories:
`chrono`, `chrono-tz`, `chrono-tz-build`, and `rustls-pemfile`.
The workspace has since migrated off `chrono` and `chrono-tz` onto `time` and
`tz-rs` (with bundled zone rules and no host timezone discovery), clearing the
three date/time advisories. Only `rustls-pemfile` remains open.
[rustls-pemfile advisory](https://rustsec.org/advisories/RUSTSEC-2025-0134).

`rustls-pemfile` enters through the pinned MySQL driver's Rustls feature.
Prefer a maintained release of that driver that uses the Rustls PKI PEM
API, and re-run the MySQL and MariaDB TLS lanes against the selected revision.
[MySQL driver dependencies and TLS features](https://docs.rs/crate/mysql/28.0.4),
[Rustls PKI PEM API](https://docs.rs/rustls-pki-types/latest/rustls_pki_types/pem/trait.PemObject.html).

## P09 dependency and lint review

The [remediation record](security/remediation.md) uses R10 for product
dependencies, including XML and YAML, and R14 for the engineering lint
gate. Track the MySQL driver's PEM parser under dependency maintenance.
R14 still requires a separate lint run on each candidate.

At `82e011487663f75bbdb2859ad0aa65b482540d8a` the workspace lock SHA256
was `27a3f036b56e060d3b467c4a87e86988c79fd3a451f905575b698a050dbd1ebe`.
On Linux x86_64 with Rust 1.89.0, `cargo build --workspace --locked` and
`cargo clippy --workspace --all-targets --locked -- -D warnings` both
exited zero. This development build is a reference for the procedure.
The [release checklist](release-checklist.md) requires fresh evidence on
the actual release candidate.

| Locked package | Disposition |
|---|---|
| `mysql 28.0.4` → `rustls-pemfile 2.2.0` | Still present via `phc-ext` with `rustls-tls-ring`. Keep the migration open. Recheck driver support and repeat MariaDB and MySQL TLS qualification before changing versions. |
| `quick-xml 0.41.0`, `saphyr 0.3.1` | Preserve the XML and YAML checks required by R10. |
| `chrono 0.4.45` | Present transitively via `xee-interpreter 0.2.0` in the default build despite the earlier native timezone migration. The lock has no `chrono-tz` or `chrono-tz-build`. Include the transitive dependency in future reviews. |

In a clean candidate checkout, record the full commit, `sha256sum Cargo.lock`,
toolchain, commands and results for each build and lint job. Inspect the
dependency paths with `cargo tree --locked --invert rustls-pemfile` and
`cargo tree --locked --invert chrono`. If a package is removed, verify
its absence in the lockfile and note the replacement. For each job, use
the revision and digest from that job's report as the two arguments to
`scripts/check-lock-evidence.sh`. The script compares them to the candidate
and the working lockfile. An older revision with the same digest and an
incorrect digest for the right revision must both fail. Review the actual
job results and record the dependency maintainer's decision separately.
