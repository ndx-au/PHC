# P23 Linux qualification

The typed method loop took **88.439 ms** at `62d025a`, down from 3,694.763 ms with the P22 release executable and 4,733.850 ms before M11. Both speedups (41.78× and 53.53× respectively) exceed the 10× target. Four concurrent requests finished in 146–169 ms with the expected checksum. The historical 15-second timeout did not reproduce on the baseline here. Its four requests finished in 7.73–8.05 seconds.

This report covers Linux. OpenBSD 8.0 remains unverified. The independent phase review is separate.

## FastCGI results

Each time is a median in milliseconds. The last two columns divide the indicated baseline time by the P23 time. Values below 1 indicate a slowdown.

| Workload | Pre-M11 | P22 | P23 | PHP-FPM | M11 gain | P23 gain |
|---|---:|---:|---:|---:|---:|---:|
| a1_typed_oop | 4,733.850 | 3,694.763 | 88.439 | 30.745 | 53.53× | 41.78× |
| a1_untyped | 93.757 | 90.006 | 105.135 | 10.337 | 0.89× | 0.86× |
| a2_cow_array | 1,478.553 | 23.297 | 25.450 | 4.446 | 58.10× | 0.92× |
| a3_cyclic_gc?n=4000 | 472.507 | 445.066 | 363.585 | 11.991 | 1.30× | 1.22× |
| b1_autoload | 78.171 | 60.859 | 60.435 | 2.974 | 1.29× | 1.01× |
| c1_plaintext | 1.284 | 0.873 | 0.860 | 0.482 | 1.49× | 1.02× |
| c1_json | 8.897 | 6.614 | 7.085 | 2.365 | 1.26× | 0.93× |
| c1_fortunes | 2.479 | 2.041 | 2.062 | 1.752 | 1.20× | 0.99× |
| c2_composite | 5.342 | 4.902 | 5.246 | 2.843 | 1.02× | 0.93× |
| d1_session | 125.581 | 124.644 | 124.838 | 121.638 | 1.01× | 1.00× |
| XML/XPath, 256 KiB | 28,882.854 | 81.579 | 74.292 | 16.509 | 388.78× | 1.10× |

The untyped loop had the only slower median against pre-M11. To check CPU cost, 24 additional CLI runs per binary rotated engine order on one CPU after warmup. Median child user plus system time, including process startup, was 83.70 ms before M11, 78.91 ms on P22 and 80.77 ms on P23. These ranges overlapped. The FastCGI slowdown remains unexplained. Composite improved only 1.02× over pre-M11 and was 7% slower than P22. A2, JSON, fortunes and session also had higher P23 medians than P22. The typed-loop gain does not generalize to every request.

### Method

- Linux x86-64 on a shared eight-CPU host. Each server had four workers restricted to the same two logical CPUs. The client timed each request from opening a fresh loopback connection to receiving FastCGI END_REQUEST with a monotonic clock. Measurements include routing, PHP execution and response transfer.
- PHC ran in isolate mode with 4 MiB request and upload limits, a 512 MiB aggregate buffer budget and a 180-second request timeout to accommodate the old XML implementation. The four-client typed test used a 15-second client deadline. Only disposable copies of the workload and SQLite database were used. File databases were enabled for the SQL cases. PHP 8.4.29 ran under FPM with OPcache, DOM and PDO SQLite.
- The pre-M11, P22 and P23 Linux release binaries had SHA-256 prefixes `f5cbbb400563720d`, `3ac4c3495083902f` and `352376793dcbab5a`. P23 includes typed bytecode support in `6f80d3c` and call dispatch changes in `62d025a`. Rust 1.89.0 built the candidate with `cargo build --release -p phc-cli --locked` and two jobs.
- One warmup per workload and engine was discarded. The typed loop and XML ran three measured requests per engine. Large variations in short sequential runs prompted a second series for the other nine rows. Each uses 16 measured requests with rotating and reversing engine order. The client issued one request at a time except in the explicitly reported concurrency check. The host was shared, so small differences need confirmation on dedicated hardware.
- Both loops ran 200,000 iterations and returned 616129585. A2 used 5,000 entries. A3 used 4,000 pairs. Autoload requested 200 classes. C2 read a serialized configuration and issued 15 SQLite lookups without writes. D1 started a fresh session and slept 120 ms. XML includes constructing and padding a 1,600-item document to 262,144 bytes, loading DOM and running the same XPath twice. Each query matched 400 items. The XML row excludes image processing.

## Five-minute composite soak

Four clients paced at up to 20 requests per second each sent 23,660 measured FastCGI requests in 300.066 seconds after 80 warmups. All returned 400 configuration sections and 15 rows without a write. Throughput was 78.85 requests per second. The first and last 30-second windows had p99 latencies of 24.35 and 25.58 ms, a 5.1% rise. The highest window p99 was 30.14 ms.

The server held 13 file descriptors and four scratch entries at each sample. No files remained in its scratch tree after shutdown. RSS went from 21,000 to 21,188 KiB. A least-squares fit to the warm sample and ten 30-second samples yielded +37.45 KiB/min. This short run cannot establish long-term stability or rule out slow leaks.

## Verification

The Linux workspace passed `cargo fmt --all -- --check`. Each lane ran `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked`, a locked CLI build and `phc compat-test tests/phpt --phpt`. Feature flags applied to each Cargo command. The default release CLI also passed 15/15 PHPT cases.

| Features | Clippy | Rust passed | Failed | Ignored | PHPT |
|---|---|---:|---:|---:|---:|
| Default | Pass | 390 | 0 | 8 | 15/15 |
| `--features ndx` | Pass | 403 | 0 | 8 | 15/15 |
| `--features ndx-ingress` | Pass | 407 | 0 | 8 | 15/15 |
| `--no-default-features` | Pass | 378 | 0 | 8 | 15/15 |

The initial default run exposed an obsolete test assumption. A typed return previously forced AST execution. After P23 all four updates ran in bytecode. The revised CLI test retains the typed return, adds a by-reference parameter to trigger fallback and checks the updated caller value. It observes four bytecode updates and one AST update. This qualification change affects only the test fixture. The runtime remains at `62d025a`.

### Controls

- PHP 8.4 and PHC produced matching output for coercive and strict calls, nullable and union types, defaults, nested methods, argument inspection, backtraces, named variadics and reference writeback. Strict string-to-int arguments and returns threw TypeError. Missing nullable returns, null passed to a required string, an unknown named parameter and a literal passed by reference produced matching errors.
- Inserting an unreachable frame-inspection call forced AST execution. The 300-iteration typed probe returned 399184943 in both modes. The operator report counted 300 bytecode updates normally and 300 AST updates under fallback, with zero on the opposite path in each case. The operator differential suite passed normally. Its forced-fallback negative control rejected eight bytecode groups.
- The integer specialization accepts straight-line public methods over exact integer inputs and one initialized mutable integer field. It defers writes until return. A negative shift after a write exercised fallback and left the field incremented exactly once. Other signatures and shapes use ordinary verified dispatch or the AST where required.
- The results check accepted all 644 timing records, including warmups. It rejected separate copies with a wrong loop result, a deliberately slow candidate and a missing sample.
