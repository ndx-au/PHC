# Changelog

## [0.1.0-alpha.1]

### Runtime & Architecture (M12–M15)

- The three-address register VM now runs all production PHP code. The production AST fallback and `IntegerLeaf` execution path have been removed.
- Workers share an immutable `CompiledUnit` repository. The consolidated 1.0 `phc.toml` schema supports `preload` under `[code]` and `validation = "immutable"` to keep code fixed for a generation.
- Values and strings each occupy 16 B. Short strings store up to 14 B inline (SSO). Packed and mixed arrays use a 48 B header, and compact objects use 56 B.
- Fibers suspend VM frames and can resume through native callbacks without a dedicated OS thread per fiber. The PHP stack defaults to 4 MiB.
- Supervised workers report the platform's memory controls. Linux enforces a hard cgroup limit (`cgroup_v2`), OpenBSD limits the process data segment (`rlimit_data`), and macOS samples RSS (`rss_watchdog`). Short spikes can exceed the macOS threshold.
- File sessions use cross-process `flock` locking. PNX1 admission reserves buffer capacity in proportion to the request size.
- Active HTTP/1.1 keep-alive connections can serve successive requests beyond the former fixed connection lifetime. Header reads, request bodies and execution still have deadlines.

### CMS & Compatibility Fixes

- Fixed reference binding in by-reference `foreach` loops over properties and array elements, along with cursor, fiber, session, SPL, mbstring and date handling.
- Local acceptance suites passed for WordPress 7.1.3 on MariaDB and MySQL and Drupal 11.4.11 on SQLite and PostgreSQL.

### Alpha Caveats & Known Limits

- PHC is an experimental pre-1.0 alpha. Check the [extension matrix](docs/compatibility/extension-matrix.md) for partial coverage before testing an application.
- Some workloads remain slower than PHP-FPM 8.4. See the [matched P34 measurements](docs/decisions/p34-ndx-transport-and-1-0-gate.md).
- HTTP delivery buffers responses. Explicit SAPI flush is unsupported.
- The [1.0 GA checklist](docs/release-checklist.md) still requires sustained protocol fuzzing (R06), hosted provenance and an independent rebuild (R08), repository controls review (R09), and native resource assurance (R13).
