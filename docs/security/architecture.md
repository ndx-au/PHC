# PHC security architecture and threat model

Assessment date: 2026-10-25. This describes the inspected working tree; see
[evidence](evidence.md) for revision and verification limits. PHC is pre-release.
Repository controls contribute evidence to an organisation's assurance programme;
they do not establish certification, attestation or freedom from vulnerabilities.

## Scope and intended deployment

PHC executes trusted PHP applications on dedicated Rust threads. A request isolate
separates PHP state, not operating-system authority or address spaces. An application
can read and write all its configured roots; there is no separate read-only code root.
Run with an unprivileged service account, immutable application code, private state,
OS resource limits, and a TLS reverse proxy. Hostile tenants need separate OS isolation.
The workspace forbids unsafe Rust. Dependencies include unsafe code and native SQLite.

```mermaid
flowchart LR
  U[Untrusted client] --> P[TLS proxy]
  P --> H[Hyper HTTP listener]
  P --> F[Trusted-peer FastCGI listener]
  H --> A[Admission, routing and body limits]
  F --> A
  A --> S[Static files: document-root capability]
  A --> Q[Bounded PHP queue]
  Q --> T[Dedicated PHP threads]
  T --> I[Fresh request isolate or validated warm declarations]
  I --> C[Filesystem directory capabilities]
  I --> E[Environment allowlist and request overrides]
  I --> N[Network gate]
  I --> D[Private session storage and optional database drivers]
```

## Boundaries verified against implementation

| Boundary / attack surface | Implementation and tests | Limits and residual risk |
|---|---|---|
| Client → HTTP transport | [http.rs](../../crates/phc-server/src/http.rs): Hyper parses HTTP, 30s HTTP/1 header deadline, 128 concurrent HTTP/2 streams, connection semaphore and connection lifetime. [e2e.rs](../../crates/phc-server/tests/e2e.rs) exercises real loopback HTTP. | Hyper is trusted dependency code; no claim of exhaustive request-smuggling or HTTP/2 flood testing. TLS terminates outside PHC. |
| Proxy → FastCGI | [fastcgi.rs](../../crates/phc-server/src/fastcgi.rs): trusted transport peers, 1 MiB parameter cap, request deadline, bounded STDIN, strict full parameter decoding, duplicate/control rejection and sequencing checks. `SCRIPT_FILENAME` is ignored. | Proxy supplies client address and HTTPS. Restrict listener access; peer IP is not cryptographic proxy authentication. Parser rejects invalid UTF-8 instead of replacement decoding; API now returns `io::Result`. |
| URL → script/static file | [router.rs](../../crates/phc-server/src/router.rs): single percent decode, traversal/NUL/backslash rejection, hidden/source-file restrictions, canonical document-root containment. [security_fuzz.rs](../../crates/phc-server/tests/security_fuzz.rs) checks containment across path mutations. | Canonicalisation is a routing decision; actual open uses capabilities. Stable deployment directories are required. Filename denylist is not a general secret classifier; keep all secrets outside the public root. |
| PHP → filesystem | [filesystem.rs](../../crates/phc-vm/src/filesystem.rs) pins `cap_std::fs::Dir` roots and performs operations relative to capabilities; [fs.rs](../../crates/phc-ext/src/fs.rs) mediates PHP operations. Parent-replacement test checks a symlink race after path approval. | Lexical and canonical checks alone are not authority. Capability confinement does not protect against hostile same-UID processes or hardlinks supplied by an administrator. Multiple configured roots grant combined access. |
| Upload → application state | [request.rs](../../crates/phc-server/src/request.rs): private temporary files, bounded body/file counts, multipart cleanup by ownership. [hardening.rs](../../crates/phc-server/tests/hardening.rs) verifies cancellation keeps staging owned until queued/running jobs finish. | Exact staged-file grants permit reads; moves copy through destination capabilities. Disk quotas and content validation belong to operator/application. |
| Host → PHP environment | [engine.rs](../../crates/phc-server/src/engine.rs) copies explicit server configuration into each isolate; [fs.rs](../../crates/phc-ext/src/fs.rs) applies allowlist and overrides; `get_current_user()` uses that same policy. | Server defaults deny host environment; CLI/library `SandboxPolicy::default()` intentionally grants broad access. Injected secrets remain visible to application code and its diagnostics. `gethostname`, `php_uname`, PID and load functions expose host metadata; this is not a host-anonymisation boundary. |
| PHP → network/database | [net.rs](../../crates/phc-ext/src/net.rs), DNS in [http.rs](../../crates/phc-ext/src/http.rs), and [pdo.rs](../../crates/phc-ext/src/pdo.rs) gate outbound access. File-backed SQLite needs separate opt-in; [pdo_driver.rs](../../crates/phc-ext/src/pdo_driver.rs) authorizes SQL and resets pooled PostgreSQL connections. | Network opt-in grants broad egress, without destination/redirect SSRF filtering. File SQLite opens use its native VFS outside directory capabilities. Use `sslmode=verify-full` and a suitable CA for PostgreSQL identity verification; permissive modes are compatibility options. |
| Request → next request | [engine.rs](../../crates/phc-server/src/engine.rs) creates isolates; worker bootstrap runs on a dedicated stack and validates transferable declarations; [pool.rs](../../crates/phc-server/src/pool.rs) catches unwind panics. | Shared script cache and database pool require bounded state and reset. Abort, native fault, OOM and stack overflow can still terminate the process. Warm-state checks do not replace application testing. |
| Request → resource budget | [app.rs](../../crates/phc-server/src/app.rs), [sapi.rs](../../crates/phc-vm/src/sapi.rs) and engine: bounded admission, response ownership, queue, cache, ticks, call depth, memory estimate and cooperative deadlines. [serialize.rs](../../crates/phc-ext/src/serialize.rs) checks native stack budget when decoding. | Estimated memory is not an allocator quota. Session reads/writes now have payload caps; image/YAML/XML entry points have pre-allocation/depth/node checks. Decoder scratch allocations and scanner lookahead still need platform assurance (R13); YAML now precharges input and consumes bounded events/aliases without a document event buffer; native DNS/TLS, crypto, filesystem and cleanup can outlast deadlines. Use OS limits and supervisor kill deadline. |
| Session → authenticated application | [session.rs](../../crates/phc-ext/src/session.rs): strict IDs, random generation, stable sidecar locks, atomic replacement, implicit writes discarded on failed requests. Cookie defaults: HttpOnly, SameSite=Lax, Secure inferred from trusted scheme unless overridden. | Sessions are not authentication/authorization or CSRF enforcement. Application owns login, access checks, CSRF and regeneration at privilege changes. Session filesystem uses ambient operations in a private directory; same-UID mutation is excluded. Native `SessionHandler` methods now share sidecar locking with the session manager; custom application handlers remain separately responsible for storage correctness. |
| Errors → client/logs | Server sets `display_errors=false`; app returns generic failures, request IDs and aggregate metrics. [e2e.rs](../../crates/phc-server/tests/e2e.rs) covers per-request failure containment. | PHP/config may enable diagnostics. stderr can contain application paths or application-supplied secrets. Operators restrict logs and metrics; health is public and exposes utilisation. |
| Source → build/distribution | [.github/workflows/ci.yml](../../.github/workflows/ci.yml): pinned action revisions/container digest, read-only token, two compiler lanes, locked build/test, audit/deny and redacted history scan. | Remote CI results and branch protections were not inspected. Local SPDX/checksum/signature tooling and a manual hosted-attestation workflow now exist. Published provenance, independently reproduced binaries and supported-platform evidence are not established. |

## Assets, adversaries and trust assumptions

Protect application source outside the public root, injected secrets, private session
data, uploads, database credentials/data, availability, and source/release integrity.
Adversaries include unauthenticated HTTP clients, malicious request payloads, compromised
application dependencies and compromised build dependencies. Operators, deployment code
owners and OS administrators are privileged. A compromised trusted application is a
realistic containment test, but PHC is not approved for executing arbitrary tenant code.

## Threat scenarios and treatment

| Scenario | Existing treatment | Further treatment / register |
|---|---|---|
| Read source or secrets with encoded traversal, symlink or malicious SCRIPT_FILENAME | Routing restrictions and capability opens; source/alias tests; FastCGI document-root regression | Maintain immutable public tree; expand mutation and race coverage (R06). |
| Exfiltrate via HTTP/DNS/PostgreSQL or host environment | Server deny defaults; explicit gates; environment override isolation | Audit new extensions and broad egress opt-ins (R07); USER bypass corrected (R02). |
| Exhaust threads/heap/stack/disk with parser/body/session payloads | Admission/body/output/cache limits, stack checks, cooperative cancellation | Deserializer guard corrected (R01); session payload reads/writes are capped (R04); independent OS limits remain essential (R07, R13). |
| Confuse proxy and backend using malformed FastCGI fields/sequences | Reject complete malformed parameter streams and invalid sequencing (R03) | Broader protocol state and HTTP differential testing (R06). |
| Persist state across requests or impersonate a session | Fresh isolates, warm-state validation, strict IDs, locks, regeneration and atomic persistence | Native handler lock/limit regressions now exist (R05); applications retain authentication and arbitrary-handler responsibilities. |
| Expand compressed data or construct enormous image/YAML/XML values | Decompression now bounds reads before allocation; parsed XML has input/depth/DTD limits | Image dimension, YAML expansion and XML copy guards were added; residual native resource assurance remains R13. |
| Introduce malicious dependency/release | Lockfile, source/license/advisory gates, secret scanning, signed agent-commit requirement | Hosted enforcement and verifiable release provenance (R08–R10). |

Review this model when adding an extension with host I/O, a protocol, a persistent
cache, a new database backend, warm-state transfer or changes to limits/defaults.
