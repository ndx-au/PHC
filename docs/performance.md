# Performance qualification

## M15 Linux evaluation

[The P34 decision](decisions/p34-ndx-transport-and-1-0-gate.md) reports
FastCGI medians against PHP-FPM 8.4, output checks, worker scaling, native
CPU throughput, a one-minute soak and transport stage measurements.
Use the [architecture history](../ROADMAP.md) to interpret older results.
The unified three-address register VM runs with a 4 MiB PHP stack by default.
On Linux x86_64, values, keys, slots and strings measure 16 B each. Array and
object headers measure 48 B and 56 B, excluding their backing allocations.

Keep validation modes separate. In the [1.0 configuration](operations.md),
`[code]` defaults to `validation = "checked"` and `revalidate_ms = 0`.
A positive interval permits stale code until the next check.
With `validation = "immutable"`, include dynamically loaded units in
`preload` and reload the generation to publish changes. Verify the required
APIs in the [extension matrix](compatibility/extension-matrix.md).

## Historical local baseline

Build the release binary, then run the loopback-only disposable integration lane:

```sh
cargo build --release -p phc-cli --locked
PHC_BENCHMARK=1 scripts/test-postgres.sh
```

Without PostgreSQL, run `python3 scripts/benchmark.py`; it records five workloads.
The database lane adds the sixth using generated credentials and destroys its own
container afterwards. The benchmark binds only to loopback, bounds requests and
concurrency, checks responses and serialized session increments, samples its own
server RSS, and sends SIGTERM while a confirmed PHP loop is executing. It fails if
forced termination is required. It never consumes an application database or DSN.

This snapshot uses four PHP workers, four concurrent clients and 40 requests per
workload on Linux x86_64. The JSON records the runtime commit, dirty documentation
state and exact binary SHA256. Cold means first parse in an already running server.
Unrelated host workloads and client-side Python scheduling affect these numbers.

| Workload | Requests/s | p50 ms | p95 ms | max ms |
|---|---:|---:|---:|---:|
| warm_dynamic | 842.79 | 3.509 | 5.518 | 6.5 |
| static | 916.6 | 3.194 | 4.807 | 5.624 |
| same_session | 888.66 | 3.238 | 5.402 | 5.97 |
| multipart | 863.57 | 3.69 | 5.727 | 6.768 |
| sqlite | 868.85 | 3.33 | 5.547 | 6.706 |
| postgres | 352.44 | 7.925 | 33.801 | 39.797 |

First dynamic request: 2.562 ms. Peak sampled server RSS:
16048 KiB. Active-request SIGTERM shutdown:
7.735 ms. Sampling every 10ms can miss short RSS peaks.
The final cache held five scripts and the idle PostgreSQL pool held four connections;
no ingress rejections occurred in this small workload.

This is a smoke baseline, not a production capacity result, PHP-FPM comparison,
sustained soak, memory ceiling or representative CPU profile. It does not establish
a hard shutdown bound for noncooperative native work.

## P04 supervised qualification

Run on the designated Linux x86_64 machine from a clean checkout. Build
`cargo build --release -p phc-cli --locked` there and retain its revision
and digest. Use a fresh delegated cgroup and output paths outside the checkout.

```sh
out=$(mktemp -d)
systemd-run --user --same-dir --wait --pipe --collect -p Delegate=memory -p MemoryMax=2500M \
  python3 scripts/benchmark.py --binary target/release/phc --delegate-memory \
  --workers 4 --concurrency 4 --runs 3 --requests 1000 \
  --warmup-seconds 300 --soak-seconds 1800 --qualify-soak \
  --output "$out/soak.json" --evidence "$out/stages.jsonl"
```

Each fresh server gets separate short route batches and a dynamic soak.
The soak counts correct completions after warm-up and reports interval
and overall latency rounded up to 0.1 ms. The first sample is the starting
state. Subsequent samples include the preceding interval and cumulative
worker starts. Memory includes the generator in the delegated unit.
Treat raw system evidence as local data. Publish only reviewed summaries.

Qualification requires at least 500 correct requests/s and at most 20 ms
p95 on each route batch and dynamic soak. The post-warm-up fitted service
memory slope must stay at or below 1 MiB/min. Wrong bodies, worker changes
and OOM kills fail the gate. For local harness checks omit `--qualify-soak`,
shorten durations and specify `--build-profile debug` for a debug build.
A successful smoke command can still report threshold failures. Hardware
qualification and separate application measurements remain required.

## Matched Symfony and PHP-FPM runs

Use a dedicated Linux host, a pinned PHC candidate, PHP-FPM 8.4 with shared
pdo, pdo_sqlite and mbstring modules, Composer, and a non-root account. The
[harness](../scripts/compare-profile.py) installs the locked P16 profile into
a temporary tree. It creates a fresh SQLite database and launches one worker
per process on loopback FastCGI. No running web server or application database
is required. PHC uses its threaded backend unless `--supervised-cgroup` names
a delegated parent. PHP-FPM runs with an isolated pool and no php.ini.

Have the reviewer agree on positive numeric limits for the five JSON fields
below before the run. These deliberately broad example limits are only for
testing the harness locally. They do not define a release budget.

```sh
echo '{"min_rps":0.01,"max_p95_ms":10000,"max_p99_ms":10000,"max_rss_mib_per_min":10000,"max_recovery_ms":10000}' > smoke-limits.json
python3 scripts/compare-profile.py --smoke --phc target/debug/phc \
  --fpm /usr/sbin/php-fpm8.4 --hardware shared-linux-x64 \
  --limits smoke-limits.json --output smoke-results
python3 scripts/compare-profile.py verify smoke-results "$PLAN_DIGEST" --allow-smoke
python3 -m unittest discover -s scripts/tests -p test_compare_profile.py
```

Record the printed plan digest externally when it appears, before measurement.
Set `PLAN_DIGEST` to that retained value for the separate verification command.
Remove both smoke flags for dedicated runs, use a fresh output path, identify
the hardware profile (CPU, RAM, storage and isolation), and provide the agreed
limits. Retain the plan, six raw run summaries, comparison and version evidence.
A matching digest checks consistency. It cannot attest hardware or operator
identity. Independent review of the environment and P04/P16 evidence is still
required before a support claim.

- Each of three pairs starts PHC then FPM independently. Each process warms for
  five minutes then serves thirty minutes of sequential POSTs to `/items/42`.
  Smoke mode uses 0.25 and 1 second. A window ends after the last outstanding
  request. Every response must carry HTTP status 201 and the expected JSON.
- Throughput counts successful requests per measured second, including client
  work. Nearest-rank p95 and p99 measure loopback connect through FastCGI end
  record. PHC queue and execution means use counter differences across that
  same window. Stage counts must equal measured requests. Busy slots are
  sampled each second (100 ms for smoke). Thread mode reports replacements
  as unavailable. Supervised runs require worker replacement counter deltas.
- RSS trend uses endpoint change in summed Linux process and child RSS per
  minute. Shared pages may count more than once. Recovery measures process
  start through a correct write to a new key after orderly shutdown. The
  previously committed key and the new one must both survive in SQLite.
- All six repetitions must individually meet the agreed limits. Missing runs,
  altered digests, short windows and missed thresholds fail verification.
  The harness covers this single component profile. P04 retains its separate
  WordPress and Drupal obligations.
