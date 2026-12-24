# M11 — Runtime, Concurrency & Reliability Performance Hardening

## Context

Empirical stress, soak, chaos, and matched PHP 8.4 + PHP-FPM benchmark runs across Linux and OpenBSD environments confirmed strong resource-stability fundamentals in PHC while exposing concentrated concurrency, bootstrap, VM-loop, XML/XPath, JSON, and bytecode-coverage bottlenecks.

This decision record captures the measured baseline and the architectural changes planned across M11 (`P21`–`P23`) to eliminate those bottlenecks without compromising `#![forbid(unsafe_code)]`, sandbox isolation, or PHP 8.4 semantic parity.

## Measured baseline summary

- **Ingress admission throttling (2 vCPU / 2 GiB Alpine Linux x86_64):** Default `max_body_mb = 32` and `max_buffered_body_mb = 64` charged full worst-case body permits against 0-byte `GET` requests, capping concurrency to 2 slots (96.9% `503` at 16 concurrent clients). Tuning body-buffer limits yielded 2.4× higher `200` RPS.
- **Matched 2-vCPU / 4-worker FastCGI comparison vs PHP 8.4 + PHP-FPM:**
  - `c1_plaintext`: 0.108× throughput (`9.47 ms` vs `1.12 ms` p50).
  - `b1_autoload` (200 PSR-4 files): 0.005× (`1,002 ms` vs `3.83 ms`).
  - `c1_json`: 0.013× (`369 ms` vs `3.54 ms`).
  - `a1_untyped`: 0.061×.
  - `a1_typed_oop`, `a2_cow_array`, and `a3_cyclic_gc`: timed out at 15 s (`<0.004×`).
  - `d3_xml_gd`: `DOMDocument::loadXML` 1,937× slower (`18,147 ms` vs `9.4 ms`) and `DOMXPath::query` 3,318× slower (`7,930 ms` vs `2.4 ms`).
- **Rate-limiter contention and OpenBSD S-IPC headroom:**
  - Rate-limiter pressure with 2,000 unique `X-Forwarded-For` IPs against a 500-entry map added +17.4% p99 latency.
  - On 1 vCPU / 1 GiB OpenBSD 8.0 amd64, supervised S-IPC throughput dropped 52% on 512 KiB–1 MiB payloads with transient `500` responses under a 96 MiB `RLIMIT_DATA` cap; a 64 MiB cap prevented worker spawn under the 64 MiB default `php_stack_mb`.
- **Confirmed strengths (preserve as invariants):**
  - 5-minute sustained soak showed zero RSS, file-descriptor, or temp-file leaks (`-5.58 MiB / 10k reqs`, `13 -> 13` FDs, `+0.6%` p99 drift).
  - Chaos testing (slowloris + 8,699 client RSTs) showed 0 FD leaks and `+4.2 ms` p99 impact.
  - OpenBSD 8.0 supervised workers performed 23 clean replacements with 0 zombies.

## Decision

Address the measured bottlenecks in three sequential phases (`P21`–`P23`), ordered from highest-leverage server/bootstrap contention to VM/stdlib hot paths and bytecode coverage:

### `P21` — Server concurrency, request bootstrap & S-IPC headroom

1. **Body-size-proportional ingress permits:** Charge `App::reserve_ingress` buffer permits by actual request body size (`0` permits for bodyless `GET`/`HEAD`, bounded streaming permits for chunked/unknown-length bodies) so default configuration never throttles concurrent bodyless traffic.
2. **Zero-clone class registry overlay:** Overlay `RequestIsolate::classes` over shared `Arc<ExtensionRegistry>` instead of deep-cloning extension class tables on every request bootstrap.
3. **LRU script cache with metadata validation:** Replace the 128-entry full-wipe `ScriptCache` with a 4,096-entry LRU cache using `(mtime, len)` validation and cached `FileCtx` so multi-hundred-file PSR-4 autoload graphs stay hot without thrashing.
4. **Bounded-cost rate-limiter eviction:** Replace O(N) lock-held map scans/evictions in `crates/phc-server/src/rate_limit.rs` with bounded-cost eviction under high unique-IP churn.
5. **Pre-sized S-IPC framing and `RLIMIT_DATA` accounting:** Pre-size `supervised.rs` `recv_frame` buffers for large payloads and validate/account for `php_stack_mb` against OpenBSD `RLIMIT_DATA` ceilings so workers neither fail to spawn silently nor thrash allocations on 512 KiB–1 MiB payloads.

### `P22` — VM memory accounting, hot loops, XML/XPath & JSON

1. **Threshold-gated memory reconciliation:** Replace the unconditional every-256-object full-heap `estimate_memory()` walk in `tick()` with threshold-gated reconciliation near `max_memory_bytes`, preserving deterministic `memory_limit` enforcement.
2. **In-place string concatenation:** Mutate uniquely owned `PhpValue::String` buffers in-place for `.=` (`ConcatAssign`) instead of reallocating and copying on every append.
3. **Fast-path local array assignment:** Add a fast path for local-variable `AssignDim` (`$arr[$k] = $v`) to eliminate redundant value clones and lookup overhead in copy-on-write array loops.
4. **Linear-time DOM and XPath:** Eliminate quadratic eager `apply_dom_view()` / `collect_node_text()` traversals and per-query XML re-serialization in `crates/phc-ext/src/xml.rs`.
5. **Streaming `json_encode`:** Stream pre-sized `json_encode` output directly without allocating temporary object property `Vec`s.

### `P23` — PHP 8 bytecode coverage & call dispatch

1. **Typed and OOP bytecode compilation:** Extend `crates/phc-vm/src/bytecode.rs` to compile functions with parameter type hints, return types, default parameters, and OOP methods (`$this` and property access) while preserving full PHP 8.4 coercion and `TypeError` semantics.
2. **Low-allocation call dispatch:** Eliminate per-call `String`, `Vec`, and `IndexMap` allocations and clones in `crates/phc-vm/src/call.rs`.

## Hard invariants preserved

- **`#![forbid(unsafe_code)]`** across all workspace crates; no Zend C API or unsafe shortcuts.
- **Zero new external crates** in `Cargo.lock` unless explicitly justified and reviewed.
- **Zero PHP 8.4 semantic regressions:** All `.phpt` suites, differential tests, and deterministic `memory_limit` known-bad controls must continue to pass.
- **Leak-free reliability:** Preserve 0 RSS/FD/temp-file leaks and clean supervised worker replacement under soak and chaos loads.
