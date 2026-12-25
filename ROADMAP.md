# PHC Product Roadmap

PHC is an experimental PHP 8 runtime and application server written in safe Rust.
This roadmap tracks public product milestones, the pre-1.0 architectural redesign (`M12`–`M15`), and open release-qualification gates.

## Completed Foundations

- **Core PHP 8 Runtime & Bytecode VM**: Lexer, parser, unified three-address register VM, shared immutable compiled units, request-local cycle-collecting GC, and incremental memory metering.
- **Native Standard Library**: Strings, arrays, PCRE, JSON, OpenSSL, date/time, sandboxed filesystem, cURL, GD, DOM/SimpleXML/XPath 3.1, PDO (SQLite, PostgreSQL), `mysqli` (MariaDB, MySQL), sessions, XSLT 3.0 (`xsl3`), and CommonMark XML (`markdown-xml`).
- **Application Server & Platform Supervision**: HTTP (Hyper) and optional FastCGI server, upload guards, request isolates, Linux cgroup v2, OpenBSD 8.0 amd64 `RLIMIT_DATA`, macOS arm64 sampled RSS supervision, and WSL2 parity.
- **Application Acceptance Baselines**: Documented acceptance runners for stock Drupal 11 (SQLite and PostgreSQL) and stock WordPress (MariaDB 11.4 and MySQL 8.4), plus offline smoke suites for Composer, PHPUnit, Symfony, and Laravel.
- **Standalone `ndx-ip` Integration**: Opt-in `phc_ndx_call()`, `phc_ndx_invoke()`, and `phc_ndx_peer()` over local Unix sockets to `ndx-netd` for hybrid post-quantum service-to-service communication without enabling PHP network access.
- **M11 — Runtime & Performance Hardening**: Server admission and FastCGI latency reductions ([P21](docs/decisions/p21-linux-qualification.md)), `2,922×` DOM `loadXML` / `2,746×` repeat XPath / `65×` string append / `46×` CoW array speedups ([P22](docs/performance/p22-linux.md)), and `53.5×` typed OOP bytecode VM dispatch ([P23](docs/performance/p23-linux.md)).

---

## Pre-1.0 architecture (M12–M15)

### M12 — Request isolation and admission

The transport owns the request envelope. Workers materialize PHP values inside
the request isolate. Bounded queues, persistent worker runtimes and immutable
sandbox roots reduce shared work. PNX1 admission charges actual body bytes.
File sessions use cross-process locking.

### M13 — Values and declarations

[Byte strings and arrays](docs/decisions/p27-sso-representation.md) keep
strings up to 14 bytes inline. On 64-bit builds, `PhpString`, `PhpValue`,
`ArrayKey` and `VarSlot` each occupy 16 bytes. Array and object headers
measure 48 B and 56 B respectively. [Bounded symbols and class layouts](docs/decisions/p28-layouts-objects.md)
support fixed property slots while mutable state stays request-local.

### M14 — Compiled execution

The [three-address register format](docs/decisions/p29-vm-instruction-encoding.md)
supports [guarded specialization](docs/decisions/p30-register-vm-specialization.md).
[One dispatcher](docs/decisions/p31-unified-vm-retirement.md) runs verified PHP
code, including fibers and resumable callbacks, without an AST fallback.
The default PHP stack is 4 MiB. [Compiled preload](docs/decisions/p32-rc-vs-arc-and-preload.md)
works with checked validation and closed immutable generations.

### M15 — 1.0 configuration and qualification

The [consolidated phc.toml contract](docs/decisions/p33-config-ipc-capabilities.md)
groups runtime, code, limits, HTTP and supervision settings. Consult the
[audited extension matrix](docs/compatibility/extension-matrix.md) for partial
support. The [Linux readiness evaluation](docs/decisions/p34-ndx-transport-and-1-0-gate.md)
records the PNX1 decision, matched FastCGI performance, scaling and recovery.
Outstanding targets and platform checks remain release gates.

## Open Pre-Release Qualification Gates

Production release artifacts are held until these gates close on a reviewed release candidate:

| Gate | Scope |
|---|---|
| **R06** | Sustained GitHub-hosted coverage-guided fuzzing including HTTP/2 and transport framing. |
| **R08** | Hosted provenance attestation and independent clean rebuild verification. |
| **R09** | Repository administration, branch protection, and private vulnerability reporting qualification. |
| **R13** | Native resource assurance (image decoders, YAML buffering) under supervised OS limits. |

See [docs/release-checklist.md](docs/release-checklist.md) and [docs/security/remediation.md](docs/security/remediation.md) for detailed criteria.
