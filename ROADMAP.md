# PHC Product Roadmap

PHC is an experimental PHP 8 runtime and application server written in safe Rust.
This roadmap tracks public product milestones and open release-qualification gates.

## Completed Foundations

- **Core PHP 8 Runtime & Bytecode VM**: Lexer, parser, safe-Rust bytecode VM with AST fallback, shared parsed-script cache, request-local cycle-collecting GC, and incremental memory metering.
- **Native Standard Library**: Strings, arrays, PCRE, JSON, OpenSSL, date/time, sandboxed filesystem, cURL, GD, DOM/SimpleXML/XPath 3.1, PDO (SQLite, PostgreSQL), `mysqli` (MariaDB, MySQL), sessions, XSLT 3.0 (`xsl3`), and CommonMark XML (`markdown-xml`).
- **Application Server & Supervision**: HTTP (Hyper) and optional FastCGI server, upload guards, isolate and worker modes, Linux cgroup v2 and OpenBSD 8.0 amd64 supervised workers.
- **Application Acceptance Baselines**: Documented acceptance runners for stock Drupal 11 (SQLite and PostgreSQL) and stock WordPress (MariaDB 11.4 and MySQL 8.4), plus offline smoke suites for Composer, PHPUnit, Symfony, and Laravel.
- **Standalone `ndx-ip` Integration**: Opt-in `phc_ndx_call()`, `phc_ndx_invoke()`, and `phc_ndx_peer()` over local Unix sockets to `ndx-netd` for hybrid post-quantum service-to-service communication without enabling PHP network access.

## Active Milestone — M11: Runtime & Performance Hardening

- Server bootstrap and request-path latency reduction.
- Bytecode VM, XML, and JSON throughput improvements.
- Allocation and memory-footprint profiling under sustained application workloads.
- Expanded `.phpt` conformance ratchet coverage.

See [docs/decisions/m11-performance-hardening.md](docs/decisions/m11-performance-hardening.md) for the technical scope.

## Open Pre-Release Qualification Gates

Production release artifacts are held until these gates close on a reviewed release candidate:

| Gate | Scope |
|---|---|
| **R06** | Sustained GitHub-hosted coverage-guided fuzzing including HTTP/2 and transport framing. |
| **R08** | Hosted provenance attestation and independent clean rebuild verification. |
| **R09** | Repository administration, branch protection, and private vulnerability reporting qualification. |
| **R13** | Native resource assurance (image decoders, YAML buffering) under supervised OS limits. |

See [docs/release-checklist.md](docs/release-checklist.md) and [docs/security/remediation.md](docs/security/remediation.md) for detailed criteria.
