# PHC Product Roadmap

PHC is an experimental PHP 8 runtime and application server written in safe Rust.
This roadmap tracks public product milestones, the pre-1.0 architectural redesign (`M12`–`M15`), and open release-qualification gates.

## Completed Foundations

- **Core PHP 8 Runtime & Bytecode VM**: Lexer, parser, safe-Rust bytecode VM with AST fallback, shared parsed-script cache, request-local cycle-collecting GC, and incremental memory metering.
- **Native Standard Library**: Strings, arrays, PCRE, JSON, OpenSSL, date/time, sandboxed filesystem, cURL, GD, DOM/SimpleXML/XPath 3.1, PDO (SQLite, PostgreSQL), `mysqli` (MariaDB, MySQL), sessions, XSLT 3.0 (`xsl3`), and CommonMark XML (`markdown-xml`).
- **Application Server & Platform Supervision**: HTTP (Hyper) and optional FastCGI server, upload guards, isolate and worker modes, Linux cgroup v2, OpenBSD 8.0 amd64 `RLIMIT_DATA`, macOS arm64 sampled RSS supervision, and WSL2 parity.
- **Application Acceptance Baselines**: Documented acceptance runners for stock Drupal 11 (SQLite and PostgreSQL) and stock WordPress (MariaDB 11.4 and MySQL 8.4), plus offline smoke suites for Composer, PHPUnit, Symfony, and Laravel.
- **Standalone `ndx-ip` Integration**: Opt-in `phc_ndx_call()`, `phc_ndx_invoke()`, and `phc_ndx_peer()` over local Unix sockets to `ndx-netd` for hybrid post-quantum service-to-service communication without enabling PHP network access.
- **M11 — Runtime & Performance Hardening**: Server admission and FastCGI latency reductions ([P21](docs/decisions/p21-linux-qualification.md)), `2,922×` DOM `loadXML` / `2,746×` repeat XPath / `65×` string append / `46×` CoW array speedups ([P22](docs/performance/p22-linux.md)), and `53.5×` typed OOP bytecode VM dispatch ([P23](docs/performance/p23-linux.md)).

---

## Pre-1.0 Master Blueprint (`M12`–`M15`)

> **Guiding principle:** Compile once, share immutable code, bind cheaply, execute iteratively on explicit VM frames, and discard request state completely — keeping `#![forbid(unsafe_code)]`, zero JIT, zero Zend C ABI, and full sandbox integrity.

### M12 — Ownership Boundaries, Contention Removal & Immediate Fixes

- Fix live runtime bugs: `vm_dispatch.rs` missing-key warning, binary `$s[0]` byte offset, arrow-function free-variable capture, proportional `PNX1` ingress admission, remove fake `imagegd2()` stub, and implement `imagecolorallocate()`.
- Freeze immutable `SandboxRoots` (eliminate global `Mutex`), eliminate cache-hit write locks, fix the 2 MiB source cap, add opt-in `revalidate_ms` (`0` default), and drop non-bootstrap `declared_classes` clones.
- Replace `PhpPool` single `Mutex<Receiver>` with bounded MPMC, persistent worker runtimes, and small supervised parent IPC stacks.
- Move to a transport-owned `RequestEnvelope` so Tokio stops constructing `PhpArray` directly (eliminating supervised URL-encoded double transfer).
- Qualify cross-process `session.rs` `flock` and profile `ndx-ip` cross-host transport overhead and multi-vCPU scaling.

### M13 — Native Value, Byte-String, Array & Object Foundation

- **M13a (Value, Strings & Arrays):** Native byte `PhpString` with 14-byte inline SSO + thin `Arc<Vec<u8>>` (compiler-verified to keep `PhpValue`, `ArrayKey`, and `VarSlot` at 16 bytes exact), `Cow<[u8]>` `arg_bytes()`, `ArrayStorage::{Packed, Mixed}` with lazy refs, and `FrozenValue` for shared literals and constants.
- **M13b (Symbols, Classes & Objects):** Bounded `SymbolId` / `ClassId` / `FunctionId` (never globally interning untrusted request strings), immutable `ClassTemplate` + dependency-aware `ClassLayout` linker + fixed-slot `Object` (`Option<Box<ObjectExtras>>` + fast dynamic fallback), encapsulated `PhpObject` properties, and resumable `NativeOutcome` callback contracts.

### M14 — Immutable `CompiledUnit` & Unified Iterative Bytecode VM

- Run a bounded 1-slice prototype comparing register vs. streamlined stack VM on M13 types before locking instruction encoding.
- Compile 100% of supported PHP ASTs once into immutable `CompiledUnit`s executed by a single iterative dispatcher with explicit heap-allocated `VmFrame`s and worker-local guarded inline caches.
- Move PHP fibers off OS threads onto VM frame stacks + resumable native callbacks, enabling **`php_stack_mb = 4 MiB`** default worker stacks (down from 64 MiB).
- Retire runtime AST evaluation, `IntegerLeaf`, and `mode = "worker"` (`WarmState` bootstrap snapshots), replacing worker mode with compiled `[code] preload` (`checked` and explicit `immutable` application generations).
- Run an evidence-gated `Arc` vs `Rc` evaluation for request-local values.

### M15 — 1.0 Config Consolidation & Operational Polish

- Consolidate 1.0 `phc.toml` (`[runtime]`, `[code]`, `[limits]`, `[http]`, `[supervision]`) with coherent `auto` worker/queue/in-flight defaults.
- Truthful platform supervision diagnostics across Linux cgroup v2, OpenBSD `RLIMIT_DATA`, and macOS sampled RSS watchdog.
- Complete extension capability inventory, remaining supervised IPC optimization, and measured `ndx-ip` connection reuse.

---

## Open Pre-Release Qualification Gates

Production release artifacts are held until these gates close on a reviewed release candidate:

| Gate | Scope |
|---|---|
| **R06** | Sustained GitHub-hosted coverage-guided fuzzing including HTTP/2 and transport framing. |
| **R08** | Hosted provenance attestation and independent clean rebuild verification. |
| **R09** | Repository administration, branch protection, and private vulnerability reporting qualification. |
| **R13** | Native resource assurance (image decoders, YAML buffering) under supervised OS limits. |

See [docs/release-checklist.md](docs/release-checklist.md) and [docs/security/remediation.md](docs/security/remediation.md) for detailed criteria.
