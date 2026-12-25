# Operating PHC

Build with `cargo build --release -p phc-cli --locked`; install `target/release/phc`
and an application owned by a deployment account. Run PHC as a separate unprivileged
service user with read-only code and explicit writable state directories. Keep the
listener on loopback behind a TLS reverse proxy. Server mode is experimental; read
[SECURITY.md](../SECURITY.md) before exposing an application.

A minimal configuration (paths are relative to this file):

```toml
[http]
listen = "127.0.0.1:8080"
document_root = "app/public"
front_controller = "index.php"
max_in_flight = 8
max_connections = 64
max_body_mb = 4
max_upload_mb = 4
max_static_mb = 2
buffer_budget_mb = 32
requests_per_second = 10
request_burst = 20
rate_limit_clients = 10000
trusted_proxies = ["127.0.0.1", "::1"]
ops_allow = ["127.0.0.1", "::1"]

[runtime]
backend = "threads"
workers = 4
queue = 32
php_stack_mb = 4

[code]
validation = "checked"
revalidate_ms = 0
cache_mb = 128
preload = []

[supervision]
memory_mb = 256

[sandbox]
allowed_roots = ["app"]
allow_network = false
allow_file_databases = false

[php.session]
save_path = "state/sessions"
cookie_secure = true
cookie_httponly = true
cookie_samesite = "Lax"

[limits]
request_timeout_secs = 15
request_memory_mb = 128
max_ticks = 200000000
max_call_depth = 8192
```

Validate with `phc check --config phc.toml`. Unknown keys and obsolete tables fail at startup.
The four capacity fields accept positive integers or `"auto"` (default). Worker count
is twice available parallelism clamped to 2–32. Queue size is four times the worker
count with a minimum of 64. In-flight capacity is twice the worker count with a
minimum of 16. Connections default to four times in-flight capacity with a minimum
of 128. Explicit values must satisfy workers ≤ in-flight ≤ connections.
Keep at least one HTTP, FastCGI or NDX ingress listener enabled.

Create explicit session directories owned by the service user with mode 0700. The
default session location is a stable per-document-root private directory beneath the
OS temporary directory. Upload staging is private per server instance and owned by
worker jobs until execution ends, including after client cancellation. Give staging
and sessions disk quotas. Session GC scans at most 4096 entries per invocation and
uses the same locks as active requests. Stable `.phc-lock-*` sidecars must not be
removed while any PHC process uses the directory; prune them only during offline
maintenance. Large session stores may need an external storage backend.

Admission limits cover request parsing, queued/running PHP and buffered response
ownership. HTTP and FastCGI reserve whole MiB for declared request bytes and
grow the reservation as additional bytes arrive. Empty bodies cost zero. Static
responses use a separate pool of the same size, charged by file length.
Saturation returns 503. Oversize bodies or static files return 413. Deadlines
return 504 (body receive timeouts use 408).
The optional rate limiter uses monotonic per-IP token buckets shared by HTTP and
FastCGI. Zero `requests_per_second` disables it. Exhaustion returns 429 with integer
`Retry-After`; health and metrics are exempt. Tracking is bounded by
`rate_limit_clients`: new clients are rejected while all retained buckets remain
partially depleted. Replicas have independent limits; enforce aggregate limits at
the proxy when needed. FastCGI rejects before accumulating STDIN after PARAMS.

## Reverse proxies

For HTTP, an nginx location can use:

```nginx
location / {
    proxy_pass http://127.0.0.1:8080;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $remote_addr;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_connect_timeout 3s;
    proxy_read_timeout 20s;
    client_max_body_size 4m;
}
location = /_phc/metrics { deny all; }
```

For FastCGI enable `http.fastcgi_listen = "127.0.0.1:9000"`, then use an nginx
location with `include fastcgi_params; fastcgi_pass 127.0.0.1:9000;` and explicitly
set forwarded scheme/address parameters for the deployment. PHC routes from its own
document root and ignores externally supplied SCRIPT_FILENAME. Restrict FastCGI
transport access to the proxy. Do not assume arbitrary FPM configuration is compatible.

`trusted_proxies` controls forwarded client identity and scheme. `ops_allow` controls
the transport peer allowed to read metrics. A loopback proxy can therefore expose
metrics unless it blocks the public route itself. Forwarded headers must be replaced
at the outer trust boundary, not accepted verbatim from clients.

## Lifecycle and observability

[Supervision guarantees and per-slot IPC metric definitions](decisions/p33-config-ipc-capabilities.md)
explain the memory gauge and timing counters for each backend.

`/_phc/health` exposes public liveness JSON and busy/queued counts. It does not
reserve PHP capacity or validate external dependencies.
`/_phc/metrics` reports request/status and
duration histograms, PHP failures/panics, queue/thread utilization, cache entries,
idle PostgreSQL connections, concurrency and rate rejections, body/queue/execution
stage totals and counts, timeouts/cancellations, and session-write/PG-reset failures.

`phc_script_compiles_total` counts parse attempts including dynamic source.
`phc_script_compilations_total` counts successfully built and verified file units.
`phc_function_compile_attempts_total` includes methods and closure bodies.
A warm file hit should add zero unit builds and zero callable compilations.
`phc_script_cache_retained_bytes` estimates retained syntax, source, declarations,
constant pools and code. It excludes allocator overhead and runtime class links.
`phc_script_cache_total` separates hits, misses and capacity evictions.
`phc_sandbox_fs_ops_total` counts sandbox open and metadata operations, including
descriptor checks during script loading. `phc_lock_wait_seconds_total` measures time
loading script cache snapshots and acquiring sandbox root locks. These counters span the process and
include deltas from supervised workers when their result frames arrive.
With outbound NDX configured, `phc_ndx_stage_seconds` records connect and handshake,
identity exchange, call through response body receipt, and decode as separate histograms.
Interrupted stages include time until cancellation.

For a native CPU baseline, compile `scripts/bench-cpu-control.rs` with
`rustc -O --edition 2024` and run the binary with the same CPU affinity as the server.
Pass thread counts as positional arguments, for example `2 4 8 16`.
Compare iterations per second per thread at each width.

Set `http.request_log = true` for JSON request-completion records (request ID,
status and elapsed time). Early admission rejections are represented by counters. Metrics have no URL,
session, user or database labels. Request IDs are generated unless a trusted proxy
supplies a bounded valid ID. PHP errors go to stderr with the request ID; avoid logging
request bodies, DSNs and cookies in surrounding infrastructure.

SIGTERM/SIGINT stops new admissions. HTTP, FastCGI and the PHP pool share a single
`[http]` shutdown budget, `shutdown_grace_secs` (default 5, range 1–1800).
Accepted work can finish within that budget. An unexpected listener exit initiates
the same drain. Listener failures, failed worker joins and expired drains cause a
nonzero process exit. At expiry the server signals cancellation. Native work may
still require supervisor intervention. Keep a supervisor hard deadline (for example
systemd `TimeoutStopSec=40s`, `KillMode=control-group`), `MemoryMax`, `CPUQuota`,
`TasksMax`, `LimitNOFILE`, and a private writable state filesystem. Tune those values
for measured workloads. Force termination can lose an in-progress uncommitted request.

Check a built CLI on Unix with `python3 scripts/test-lifecycle.py --phc target/debug/phc`.
The script supervises disposable HTTP and FastCGI requests across a restart.
Run `cargo test -p phc-server --lib server_lifecycle -- --nocapture` for the same
checks with a test-only unexpected listener completion and failed PHP thread join.

Use `[code] preload` for ordered PHP files compiled at boot and executed in
each request. With `validation = "immutable"`, restart the service or call
`Engine::reload_generation()` to replace the verified application. Budget
for both generations while requests finish.

Use `scripts/benchmark.py --help` for a small reproducible baseline. It is not a
capacity forecast. Profile representative real applications before proposing bytecode,
a GC, a shared session backend or a different queue/pool design. The 2026-11-15
Drupal `perf` profile deferred bytecode; see
[bytecode-decision-2026-11-15.md](performance/bytecode-decision-2026-11-15.md).

## Supervised worker pilot on Linux

For a single trusted app, set `runtime.backend = "supervised"` and `supervision.cgroup` to an absolute
delegated cgroup v2 parent. `runtime.workers` sets the number of independent
workers, and `supervision.memory_mb` sets the budget for each worker
process (default 256 MiB).
Set the delegated parent's `cgroup.subtree_control` to include `memory` and
run the frontend in a separate leaf. Use a service manager that cleans up the
whole service cgroup on exit. PHC creates a sibling leaf for each worker
and fails startup if it cannot configure or boot the pool.

The worker budget covers PHP, caches, native state, and IPC buffers. Use
`limits.request_memory_mb` for the PHP-visible budget, and allow additional headroom
in the worker budget. Swap is disabled in the worker leaf. Limit the overall
service separately, including the frontend and non-PHP work. Keep the
delegated cgroup paths outside the application's sandbox roots. The pilot
uses bounded JSON metadata and binary body frames and currently requires UTF-8
paths for configuration and dispatch.

An expired active job returns 504 and triggers retirement. An early worker
exit or OOM returns 500. Upload and admission resources held by the execution
stay with the retired worker until it has been reaped and its group is empty.
The next job assigned to that slot starts a replacement from the running
server executable. Other slots continue serving. PHC does not replay a killed job. A
database commit or file write can already be visible when the client receives
an error. Frontend metrics cover admission and queue usage. The protected scrape
also reports each worker slot's cgroup memory use, peak, configured limit,
OOM kill count, population, and successful replacement count. Slot labels
remain stable when a worker is replaced. Child-local cache occupancy and database
pool gauges are unavailable in this pilot.

Run the disposable HTTP timeout, FastCGI routing, and kernel OOM test from the repository root.

```sh
cargo build --release --locked -p phc-cli
systemd-run --user --wait --pipe --collect --working-directory="$PWD" \
  --property=Delegate=memory --property=MemoryMax=384M \
  --property=RuntimeMaxSec=45s python3 scripts/test-supervised-worker.py \
  --binary target/release/phc --workers 2 \
  --evidence "scratch/validation/supervised-$(date +%s).jsonl"
```

The WordPress and Drupal acceptance runners accept `--supervised-cgroup PATH`
to run the same assertions in a delegated unit. They default to two workers
with 768 MiB each. Use `--supervised-workers` and `--supervised-memory-mb` to match the
deployment being tested. The JSON report records the worker count and budget.
Pass a new path under `scratch/validation/` with `--evidence-log` to retain
startup, provisioning, completed checks, and cleanup checkpoints. The probe
and application runners sync each event to disk and sample every two seconds.
Records include the boot ID, elapsed time, host memory and I/O pressure,
and memory usage, peak, limits, swap and OOM counters for accessible cgroups.
CPU time and anonymous, file, and kernel memory are sampled separately.
Worker process RSS and high-water RSS are sampled separately from cgroup
charges. Shared executable pages can be charged outside the worker leaf.
Application evidence includes the disposable database cgroup after provisioning.
A log without a terminal event shows where observation stopped. Keep these
telemetry files local. The runners' separate JSON reports are public-safe.

Use the same recorder for a bounded workspace test run.

```sh
run_id=$(date +%s)
cargo_bin=$(command -v cargo)
systemd-run --user --wait --pipe --collect --working-directory="$PWD" \
  --property=MemoryMax=4G --property=MemorySwapMax=0 \
  --property=CPUQuota=200% --property=RuntimeMaxSec=15min \
  python3 scripts/validation_evidence.py --lane cargo-test-workspace \
  --log "scratch/validation/workspace-$run_id.log" \
  --evidence "scratch/validation/workspace-$run_id.jsonl" -- \
  "$cargo_bin" test --workspace --locked -j 2 -- --test-threads=2
```

For example, run one bounded MariaDB lane in a transient user unit.

```sh
systemd-run --user --wait --pipe --collect --expand-environment=no \
  --working-directory="$PWD" --property=Delegate=memory \
  --property=MemoryMax=2G --property=MemorySwapMax=0 \
  --property=CPUQuota=200% --property=RuntimeMaxSec=30min bash -c '
    set -eu
    entry=$(cat /proc/$$/cgroup)
    group=/sys/fs/cgroup${entry#0::}
    mkdir "$group/frontend"
    printf "%s\n" "$$" > "$group/frontend/cgroup.procs"
    printf "+memory\n" > "$group/cgroup.subtree_control"
    run_id=$(date +%s)
    exec scratch/acceptance-tools/bin/python scripts/accept-wordpress.py \
      --engine mariadb --supervised-cgroup "$group" --keep-failed \
      --evidence-log "scratch/validation/wordpress-mariadb-$run_id.jsonl" \
      --output "scratch/validation/wordpress-mariadb-$run_id.json"
  '
```

The unit limit covers the runner, browser and PHC. The fixture scripts
configure the Docker databases with their own memory and CPU limits and
disable swap for those containers.

Run the fixed native adapter corpus through a supervised worker with
separate PHP and OS memory budgets.

```sh
systemd-run --user --wait --pipe --collect --working-directory="$PWD" \
  --property=Delegate=memory --property=MemoryMax=256M \
  --property=MemorySwapMax=0 --property=CPUQuota=100% \
  --property=RuntimeMaxSec=3min python3 scripts/test-native-limits.py \
  --supervised --binary target/release/phc \
  --evidence "scratch/validation/native-http-$(date +%s).jsonl"
```

For a local overhead comparison, run `scripts/benchmark.py` before and after
adding `--supervised-cgroup "$group"`, with the same binary, `--workers`,
`--concurrency`, `--requests` and `--runs`. Give both runs new `--output` and
`--evidence` paths. The reports distinguish frontend RSS from worker cgroup
charges and worker RSS. Compare matching workloads before deciding on a
throughput or tail-latency budget.

## Release checklist

Run both toolchain lanes, live PHP fixtures, disposable PostgreSQL/TLS tests, advisory
and license checks, and a redacted secret/history scan. Review tracked files and ignored
plans separately; never add ignored private inputs as part of a blanket commit. Verify
signed agent commits and package both license texts. CI evidence is required before a
release; a local successful build alone does not establish production readiness.

## Native value limits

Security-readiness hardening adds fixed caps in addition to configured request limits:

| Operation | Current guard |
|---|---|
| Native session storage | At most 16 MiB and a share of remaining estimated memory; capped reads and serialization preflight; oversized persistence leaves the original file intact. |
| XML input / tree copies | 16 MiB input, depth below 128, at most 65,536 parsed nodes; copy/depth/node budgets for edits; DTDs and self-append rejected. |
| YAML values | Input capped at the lesser of 4 MiB and remaining estimated memory / 256 before scanning; one-event pull adapter, depth 64, 65,536 charged node units, bounded bytes, precharged anchor/alias clones and bounded emission. |
| Images | Side length at most 8,192; checked pixel sizing against remaining estimated memory before allocation/decode/resample; decoder limits and crop reservations. |
| Decompression | At most 32 MiB and a share of remaining estimated memory; expansion overrun is rejected rather than truncated after allocation. |

These are implementation caps, not additional phc.toml options or exact PHP parity
promises for oversized values. Rejecting a value is preferable to granting host authority
or allocating without a bound. Session serialization uses conservative overhead estimates.
Metadata-only image size queries use fixed-header parsing, and encoded output is capped.
Native decoder scratch allocations and scanner lookahead still require platform assurance
(R13); these checks are not hard allocator/CPU limits. Keep OS memory/CPU/disk
quotas and a supervisor termination deadline. See the [follow-up](security/followup.md).
