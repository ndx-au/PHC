# P34 transport and 1.0 readiness

## Experiment 4

Run from the repository root on Linux x86_64 with a private temporary
directory on a trusted path. The broker and adapter check Unix peer ownership.

```sh
export CARGO_BUILD_JOBS=2
cargo build --release --locked --features ndx-ingress
phc="${CARGO_TARGET_DIR:-target}/release/phc"
python3 scripts/bench-p34-transport.py "$phc"
cargo test --locked -p phc-server --features ndx-ingress ndx::
cargo test --locked -p phc-server --features ndx-ingress ingress::tests
```

The [local harness](../../scripts/bench-p34-transport.py) runs separate PHC
caller and handler processes. A Python broker checks a fresh nonce on each
POST, forwards the pinned C1 metadata over a fresh Unix socket, reads through
EOF and returns the PHP body. The handler emits two bytes. After 20 warmups,
1,000 serial calls contribute to the stage means. Outbound measurements use
PHC's stage counters. Adapter timings use a monotonic clock. The broker call
includes the entire adapter exchange, and the adapter wait includes server
work. Adding these nested intervals would double count it.

| Boundary | Mean µs | Median µs where sampled |
|---|---:|---:|
| PHP outbound call, total | 2,093.79 | |
| Broker socket checks, connect and HTTP/1 handshake | 236.10 | |
| Identity request and fresh nonce | 337.53 | |
| Broker POST through response read | 1,470.79 | |
| Broker reply decode | 5.64 | |
| PNX1 exchange, total | 978.15 | 885.42 |
| Socket creation and connect | 69.37 | 63.89 |
| Frame encode and write | 79.33 | 64.96 |
| Wait and read through EOF | 792.75 | 710.25 |
| Response frame decode and checks | 36.69 | 34.44 |
| Ingress credential and permit checks | 4.18 | |
| Body read after frame parsing | 2.70 | |
| Worker queue | 84.43 | |
| Request materialization | 37.58 | |
| Handler execution | 118.76 | |

The admission counter measures successful credential, connection and request
slot checks before frame reading. Later byte charging, frame parsing, routing,
scheduling and response writing are included in the exchange. Stage counters
do not partition all elapsed time. These shared-host measurements include
Python overhead and concurrent compilation.

**Keep one request per PNX1 connection and fresh local Unix sockets as the
permanent 1.0 transport.** Connect and frame write together averaged 0.149 ms,
about 15% of the adapter exchange. Broker setup took about 11% of the outbound
call. The largest interval was the broker POST. Local setup does not dominate.
No PNX2 or coordinated HTTP/2 pooling is justified by this experiment.
The historical 13.6 ms cross-host median and proposed 3–6 ms target concern a
different path. This experiment cannot attribute the difference to TLS or
establish remote performance.

A second 1,000-call run on the final release build measured 2.541 ms mean
outbound duration, including 0.222 ms broker setup, 0.475 ms identity,
1.785 ms POST and 0.007 ms reply decode. PNX1 averaged 1.139 ms end to end
(1.122 ms median). Mean connect, encode/write, wait/read and decode were
80, 83, 927 and 49 µs. Admission averaged 5 µs and execution 154 µs.
Setup remained a minority of the exchange in both runs.

### Negative controls

All three passed in the Linux ndx-ingress workspace test run.

- `write_delivery_and_metrics` drops the broker after receiving the C2 POST.
  PHP reports transport failure with `isAmbiguous() === true` and retryable
  false. The broker accepts exactly one connection, including a check for
  queued retries after the call returns.
- `revoked_target_denied_on_every_concurrent_call` allows one C1 call, then
  returns REVOKED for the same target. All four concurrent calls must report
  auth_denied and the revocation code, starting with the next request. The
  mock checks each new identity nonce. The broker owns the authorization
  decision. This checks PHC's response to revocation at that boundary.
- `eight_held_c1_exchanges_fit_default_body_budget` holds eight C1 exchanges
  before sending the zero body lengths required by C1. All eight must return
  200 and EOF, with zero rejections and all slots reusable under the default
  64 MiB buffer budget and 32 MiB body limit.

## Matched FastCGI qualification

Run the [readiness script](../../scripts/bench-p34-readiness.py) after the
locked release build above. It needs Linux procfs, eight logical CPUs,
Python 3, taskset, rustc and Docker with the PHP 8.4 FPM Alpine image.
The container runs under the invoking UID and GID with a disposable fixture
mount. Only loopback listeners are used.

```sh
python3 scripts/bench-p34-readiness.py "$phc"
python3 scripts/qualify-symfony.py --phc "$phc" --controls
```

The matched run uses four PHC thread workers or four static FPM children,
restricted to the same two logical CPUs with taskset and Docker CPU affinity.
PHP-FPM 8.4.29 reported active OPcache. Four clients each warm up twice and
time eight requests. Each sample starts before a new loopback TCP connection
and ends after FastCGI completion. Every body must match the PHP reference
byte for byte. The three autoload rows share one FPM reference. Other PHC
rows use checked validation with zero TTL. These are local medians in ms.
Anything below the upper target bound meets the latency goal.

The [P30 cases](../../scripts/bench-p30-vm.py) supply the 200,000-call
counter, 200,000-iteration loop, 5,000-key copy and mutation, 4,000 cyclic
pairs, 500-row JSON round trip and 200-class PSR-4 workload. Fortunes sorts
and escapes 15 SQLite rows. Composite encodes 400 settings and 15 separate
query results. XML loads exactly 256 KiB and runs the same XPath twice
over 10,081 matching items. Each session client sleeps 120 ms holding its own
lock. Input shape, shared CPU capacity and client overhead affect comparisons
to historical timings. The results compare today's two engines on identical
inputs, without claiming a speedup over older fixtures.

| Workload | FPM | PHC | Target ms | Result |
|---|---:|---:|---:|---|
| c1_plaintext | 1.293 | 1.237 | 0.55–0.75 | Miss |
| c1_fortunes | 1.875 | 1.817 | 1.8–2.1 | Met |
| c2_composite | 2.852 | 3.808 | 3.3–4.2 | Met |
| c1_json | 2.714 | 5.868 | 3.0–4.5 | Miss |
| a1_typed_oop | 42.927 | 140.104 | 40–65 | Miss |
| a1_untyped | 6.042 | 90.916 | 20–35 | Miss |
| a2_cow_array | 2.691 | 25.603 | 8–13 | Miss |
| b1_autoload checked 0 ms | 1.303 | 19.282 | 6–15 | Miss |
| b1_autoload checked 2000 ms | 1.303 | 24.251 | 6–15 | Miss |
| b1_autoload immutable + preload | 1.303 | 10.986 | 6–15 | Met |
| a3_cyclic_gc | 2.769 | 71.828 | 35–90 | Met |
| exact256 | 83.650 | 570.060 | 35–55 | Miss |
| d1_session | 121.403 | 124.557 | — | Parity only |

All workloads matched PHP output. Fortunes and composite were within 1.34×
of FPM. Plaintext missed its absolute target even though FPM also exceeded
that bound. Repeat the floor measurement on dedicated hardware. Both checked
autoload settings missed. The short sample does not establish a TTL benefit.
Profile file validation and class binding separately. Prioritize XPath result
materialization, JSON conversion, method and arithmetic dispatch, and mixed
array copying for follow-up measurements. The GC and immutable autoload
targets passed despite large relative gaps. These misses remain open for
release review.

## Scaling on eight logical CPUs

The harness rotates the order of three widths for three rounds. At each
width, one client per worker warms five requests and measures 100 on a new
immutable server preloading the 200 class files. Script compilations and
function compilation attempts stayed flat after warmup. The
[native control](../../scripts/bench-cpu-control.rs) runs separately on the
same CPU set in each round. Both columns report medians.

| Workers or threads | Warm autoload requests/s | Native million iterations/s |
|---:|---:|---:|
| 2 | 415.84 | 647.11 |
| 4 | 577.37 | 918.90 |
| 8 | 938.81 | 1,696.11 |

Eight workers outperformed four in every round. Median PHC efficiency at
eight relative to two was 56.4%, versus 65.5% for the native control.
The 20-CPU sweep remains open, including 16-worker autoload efficiency
of at least 50% with no regression from eight, typed OOP efficiency of at
least 65% and plaintext throughput of 55,000 requests/s.

## Soak and recovery

After 400 warmup requests, four FastCGI clients ran composite continuously
for 60 seconds. All 40,026 responses matched (0% errors). Quiescent RSS
rose from 17.83 to 18.55 MiB. The server held 13 descriptors at both
snapshots and left zero scratch files. The six consecutive 10-second
nearest-rank p99 values were 13.76, 11.31, 12.17, 13.53, 18.98 and
16.89 ms. Population variance was 7.14 ms². The final window was 22.8%
above the first. Tail stability needs a longer dedicated run.

With 32 HTTP clients trickling incomplete headers, the server logged 512
intentional FastCGI resets. All 32 interleaved probes and 100 subsequent
recovery requests matched. The same process returned to 13 descriptors
and zero scratch files, with RSS at 19.53 MiB. The short run shows no
descriptor leak. It cannot establish long-term memory stability.

## Release disposition

**Hold 1.0 sign-off.** This is Linux x86_64 evidence with Rust 1.89.0.
Maintainers qualify OpenBSD, macOS and WSL2 separately on native systems.
The default 4 MiB PHP stack was active. [P31](p31-unified-vm-retirement.md)
removed production AST fallback. [P33](p33-config-ipc-capabilities.md)
measured an 18.99% supervised bulk throughput penalty against a 30% limit.
That result belongs to the earlier build.

The locked Symfony profile exposed a compiler failure on omitted positions
in short destructuring. The compiler now skips those indices without reading
them and distinguishes them from explicit nulls. The [differential suite](../../scripts/verify-p30-vm.py)
checks nested, reference and ordinary patterns. Both servers use Symfony's
`send(false)` for complete buffered responses. The default explicit SAPI
flush remains unsupported. Routing, HttpFoundation, SQLite and the negative
controls passed. Offline Laravel and Symfony smoke tests also passed.
Full application acceptance, including WordPress and Drupal, release defect
triage and the [remaining checklist](../release-checklist.md) still require
candidate-specific evidence.
