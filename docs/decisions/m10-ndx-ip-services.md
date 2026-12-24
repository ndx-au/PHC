# M10 — Capability-scoped NDX-IP services for PHP applications

## Context

PHC executes PHP 8 applications inside request-local isolates with deny-by-default sandboxing (`sandbox.allow_network = false`). Applications that need to call private internal services or expose mutually authenticated machine-to-machine endpoints currently have to enable ambient networking or sit behind an external proxy that cannot enforce PHP-level capability boundaries.

`github.com/ndx-au/ndx-ip` provides stable cryptographic device identities, explicit C1/C2 service grants, hybrid mutual TLS 1.3 over WireGuard/userspace IPv6, live revocation, and an authenticated `ndx-netd` Unix domain socket broker designed for non-Go runtimes.

## Decision

Adopt `ndx-ip` into PHC as an opt-in, `#![forbid(unsafe_code)]` Rust integration with zero new workspace crates:

- **Outbound C1/C2 calls (`--features ndx`):** Communicate with `ndx-netd` over its authenticated Unix domain socket broker using `tokio::net::UnixStream::peer_cred()` and `hyper` HTTP/1.1.
- **Verified inbound ingress (`--features ndx-ingress`):** Accept authenticated requests from an `ndx-netd` ingress adapter over a dedicated Unix listener using the `PNX1` binary-framed single-request-per-connection protocol.
- **NO-GO:** Pure-Rust reimplementation of the `ndx-ip` overlay/cryptographic protocol inside PHC, and Go FFI or shared-library embedding.
- **DEFER:** Transparent `curl_*` interception, `phc_ndx_identity()` / `phc_ndx_resolve()` / `phc_ndx_verify()`, and native PDO/mysqli database stream coupling.

## Day-0 sandbox prerequisite

Before claiming a hardened NDX-only application profile, close the mutable INI bypass on process execution:

- Move process-execution permission into immutable host policy (`SandboxPolicy.allow_proc_open`, default `false` in server mode) rather than reading mutable per-request INI state.
- Make `phc.*` security INI keys read-only so `ini_set('phc.allow_proc_open', '1')` and equivalent overrides cannot widen host policy.
- Deliver this repair as `P18-S01` so it is independently publishable regardless of M10 schedule.

## PHP API contract

- **`phc_ndx_call(string $operation, array $params = []): array`** (P18): Executes an operator-configured C1 read operation.
- **`phc_ndx_invoke(string $operation, string $operationId, string $jsonBody, array $params = []): array`** (P19): Executes an operator-configured C2 write/action operation. Validates that `$jsonBody` is valid UTF-8 and valid JSON (non-empty; use `"{}"` for an empty object) and within `max_request_bytes <= 256 KiB` before requesting a broker nonce. PHC submits at most one broker POST per call (zero automatic C2 retries).
- **`phc_ndx_peer(): ?array`** (P20): Returns a copy of the immutable verified inbound peer context, or `null` whenever ingress context is absent (including CLI, worker bootstrap, HTTP, and FastCGI).
- **Missing outbound authority:** Outbound calls (`phc_ndx_call`, `phc_ndx_invoke`) fail closed when request authority is absent (including CLI and worker bootstrap/preload) by throwing `PhcNdxException` with `category = 'policy'` and `isAmbiguous() = false`.
- **`PhcNdxException extends RuntimeException`:** Exposes `getCategory()`, `getWireCode()`, `isRetryable()`, and orthogonal `isAmbiguous()` backed by `DeliveryState` so C2 delivery uncertainty (e.g., lost response after send) is modeled independently of failure category. Native memory-limit exhaustion (`reserve_native()` / `memory_limit`) remains an uncatchable VM signal.
- **Path templates and parameters:** Operator-configured paths use compiled whole-segment `{param}` templates typed as `segment | decimal | uuid | hex`. Parameters enforce strict no-coercion strings and support PHP 8 named arguments.
- **Response hygiene:** Expose only allowlisted response headers (`content-type`, `etag`, `cache-control`, `retry-after`, `x-request-id`, `x-ndx-operation-id`) and reject non-identity `Content-Encoding`.
- **Feature gating:** `--features ndx` registers `extension_loaded('ndx') === true` and outbound symbols (`phc_ndx_peer` requires `ndx-ingress`). When compiled out, `extension_loaded('ndx')` is `false`, no NDX symbols exist, and `[ndx]` in `phc.toml` fails configuration loading clearly.

## Runtime and security seams

- **Isolate authority vs. accounting:** Install immutable host authority (`Arc<NdxRequestContext>`, carrying an immutable `server_deadline` immune to `set_time_limit()`) via `RequestIsolate::set_service()`. Track mutable per-request call counts and byte budgets in `ExtState` (`NdxRequestUsage`).
- **Fiber-safe execution:** `BrokerExecutor` uses a Tokio `Handle` in threaded mode and `Mutex<tokio::runtime::Runtime>` (current-thread) inside `Arc<BrokerClient>` in supervised workers. The mutex is held only during blocking `block_on()` and never across PHP callbacks, avoiding thread-local storage issues across PHP fiber OS-thread transfers.
- **Unix socket peer authentication:** Open a fresh Unix connection per operation. Verify parent directory ownership/permissions and authenticate the connected daemon UID via `UnixStream::peer_cred()` (the socket inode itself is owned by the client UID per `ndx-ip/broker/socket.go`).
- **Typed request origins and rate limiting:** Refactor `RequestHead` peer/local endpoints into `RequestOrigin` (`Http | FastCgi | Ndx`), replacing `IpAddr`-only rate-limit keys with `RateLimitKey::Ndx { network, device }` for ingress.
- **Observability:** Emit low-cardinality Prometheus metrics (`phc_ndx_calls_total`, `phc_ndx_call_duration_seconds`, `phc_ndx_call_failures_total`, `phc_ndx_ambiguous_writes_total`, `phc_ndx_ingress_rejections_total`, `phc_ndx_ingress_disconnects_total`) using only bounded labels (never device IDs, operation IDs, capability hashes, or rendered paths).
- **Ingress routing and listener lifecycle:** Bind each ingress service to a fixed document-root-validated `handler` script and deny `/_phc/*`, static files, directory redirects, and arbitrary script selection. Support explicit `[server] http_enabled = false` for ingress-only deployments, failing fast on `--listen` CLI conflicts or when zero listeners are enabled.
- **`PNX1` framing and cancellation:** Single request per Unix connection (`PNX1` magic, 16 KiB JSON metadata cap, bounded body length, canonical decimal string `generation`). The adapter keeps its write half open after sending the request body so EOF or reset actively drops the PHC dispatch future via `CancelOnDrop`; unexpected trailing bytes fail as a protocol violation.

## Upstream `ndx-ip` prerequisite track

M10 depends on bounded, pinned upstream `ndx-ip` deliverables:

1. **Protocol fixtures (P18/P19/P20):** Cross-language broker protocol fixtures for conformance testing.
2. **Online renewal and certificate lifecycle (P19/P20):** Equivalent-authority `SameAuthority` predicate, coherent snapshot-pointer handling during resolution (`broker.go`), handshake-expiry renewal continuity (`engine.go`), and atomic >25h transport certificate refresh preserving pinned SPKI.
3. **Optional ingress in `cmd/ndx-netd` (P20):** Shared-engine `AcceptVerified()` HTTP/2 ingress forwarding over `PNX1` with cross-language `PNX1` fixtures.

## Consequences and exclusions

- **Zero default cost:** Builds without `--features ndx` incur no NDX dependencies, no extra request metadata, and no runtime overhead.
- **Explicit exclusions:** Does not alter `sandbox.allow_network` semantics, does not introduce ambient service discovery or load balancing, does not couple PDO/mysqli to overlay streams, and does not replace or waive existing `P04` or `P09` qualification gates.
