# P33 configuration, supervised IPC and extension reporting

## Startup contract

[Operations](../operations.md) describes the 1.0 schema. Startup rejects old
tables, unknown fields, conflicting listener and admission settings, a TTL on
immutable code, and incompatible backend and OS settings. CLI overrides apply
before validating the file. Capacity follows the resolved upstream values,
including explicit worker counts. The PHP stack defaults to 4 MiB and the
compiled code cache to 128 MiB. PHP settings use `php.ini` and `php.session`.
Sandbox and NDX permissions remain separate from VM resource limits.

`phc check --config phc.toml` prints the configured guarantee without opening
listeners or probing delegation. Serve logs the guarantee after worker startup.
The protected scrape exports `phc_supervision_info`,
`phc_supervision_memory_limit_bytes` and `phc_runtime_php_stack_bytes`.

| Backend and platform | Enforcement | Meaning of the memory gauge |
|---|---|---|
| Threads, all platforms | none | Zero. In-process VM memory and timeout quotas only. |
| Supervised Linux | cgroup_v2 | Hard memory.max per worker cgroup with cgroup.kill on retirement. |
| Supervised OpenBSD | rlimit_data | Hard process data limit. Leave at least 48 MiB beyond the stack. |
| Supervised macOS | rss_watchdog | Reactive RSS threshold. Darwin does not enforce hard RLIMIT_DATA or RLIMIT_AS limits. Short spikes can exceed the threshold before reaping. |

Both BSD and Darwin use per-slot process groups. Only Linux was exercised
natively for P33. Platform label tests cover all three supervised mechanisms.

## Private worker protocol

Each slot reuses JSON storage and receives binary data directly into owned
buffers. The parent can reclaim a response only after the last transport lease
drops. A child can reclaim an exclusively owned raw or URL-encoded body after
execution. Each side keeps at most one metadata allocation and one body
allocation, each capped at 2 MiB. Larger frames remain subject to the existing
wire limits and their allocations are discarded. The frame length check,
deadline polling, staged upload lifetime and process retirement rules remain
in force.

Counters with prefix `phc_supervised_worker_` accumulate across child
replacements under the same slot label. Compiles count compiled units, source
stats count script stamp reads and executions count completed result frames.
The first result includes startup compile deltas. A child killed before it
returns a frame can lose those deltas. IPC bytes include framing and metadata
in both directions for completed exchanges. Transfer nanoseconds measure
sending the job and draining the result after the first result length arrives.
Round-trip nanoseconds also include the wait for PHP. Reaps and replacements
are separate lifecycle events.

## Matched bulk transfer

Run on Linux x86_64 with cgroup v2 delegation and a locked release binary.

```sh
cargo build --release --locked
systemd-run --user --scope -p Delegate=yes python3 scripts/bench-p33-ipc.py --binary target/release/phc
```

Four persistent HTTP clients each send ten warm-ups and 200 timed binary
POSTs to four workers. The script echoes 1 MiB through php://input. Each client
checks status 200 and all 1 MiB returned. Five runs per backend alternate order,
for 4,000 timed requests each. Supervised workers have a 96 MiB ceiling.
The penalty is 100 × (1 − median supervised RPS / median thread RPS).

| Backend | Run 1 | Run 2 | Run 3 | Run 4 | Run 5 | Median requests/s |
|---|---:|---:|---:|---:|---:|---:|
| Threads | 571.52 | 589.59 | 549.29 | 592.14 | 567.27 | 571.52 |
| Supervised | 475.25 | 442.26 | 467.82 | 372.59 | 462.97 | 462.97 |

The measured throughput penalty was **18.99%**, below the 30% target.

These are local throughput observations. Latency and performance on other
platforms require separate measurements.

## Extension audit

The [matrix](../compatibility/extension-matrix.md) groups global names by the
PHP 8.4 reference extension and distinguishes class-only and feature-gated
APIs. The audit inspected registrations, aliases, closures, constant returns,
unused inputs and state changes across the extension sources and VM builtins.
It found successful returns for work that never ran, including advisory file
locks, MySQLi result binding, SAX handler registration and SAPI output controls.

File locks now operate on open descriptors. Pipe close returns child status.
DOM ID lookup, image alpha handling and selected character conversions now
perform real work. Unsupported handlers and result binding are absent, and
unsupported options fail. MySQL client reporting identifies the Rust adapter.
The PHP comparison fixture tests that both clients identify themselves and
does not require PHC to claim mysqlnd. No extension completeness claim follows
from a function count.

The default build reports 31 modules and registers 675 global functions,
including the two Markdown helpers. The minimal build registers 673.
NDX adds two outbound functions and ingress adds one peer function.
The registry and PHP 8.4 ownership checks passed in all four builds.
The matrix labels all 32 advertised modules across feature combinations
as partial. The implemented row covers only the two Markdown helpers.
