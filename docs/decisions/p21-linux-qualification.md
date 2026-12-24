# P21 Linux measurements

Compared baseline `2575a5b` with `c1745d6` on a shared Linux x86-64 host
using Rust 1.89.0. Both binaries used
`cargo build --release -p phc-cli --locked` with two build jobs.
The server ran on two CPUs with four workers. The local load generator ran
outside that affinity restriction. Each closed-loop sample used a two-second
warmup and ten seconds of measurement. These results apply to this host.
The earlier virtual machine measurements used a different environment.

## Admission and FastCGI

At 16 clients with default limits, HTTP GET of `c1_plaintext.php` returned
277,408 busy responses in 298,397 attempts (92.97%) before the change.
All 87,490 attempts succeeded after it. Successful throughput rose from
approximately 2,099 to 8,748 requests per second.

For FastCGI, four clients used isolate mode with 4 MiB body and upload limits
and a 512 MiB aggregate buffer budget. The reference used PHP 8.4.29 FPM
with four static workers and OPcache enabled without timestamp checks.
Each cell shows p50 milliseconds and requests per second.

| Script | Baseline | P21 | PHP FPM |
| --- | ---: | ---: | ---: |
| `c1_plaintext.php` | 1.717 / 2,121 | 0.908 / 3,984 | 0.534 / 6,698 |
| `b1_autoload.php` | 63.619 / 56.62 | 44.985 / 88.38 | 1.948 / 1,899.51 |

Both PHC builds matched PHP output on two successive calls, including 200
autoloaded classes and checksum 122948. The combined changes raised throughput
1.88× and 1.56× respectively. The measurements do not isolate the contribution
of each optimization. Autoload remains substantially slower than PHP FPM.

## Rate limiting

Sixteen HTTP clients used `-unique-xff 2000` with a trusted local proxy,
500 buckets, a 10,000 request burst and 10,000 requests per second per client.
The supplied generator cycles through 1,993 valid addresses and seven malformed
values that fall back to the peer, yielding up to 1,994 keys.

| p99 milliseconds, disabled → enabled | Baseline | P21 |
| --- | ---: | ---: |
| Ten-second sample | 10.685 → 9.217 | 5.464 → 4.996 |
| Median of three alternating five-second runs | 11.237 → 10.380 | 4.168 → 4.476 |

One baseline repeat with limiting disabled had six busy responses. All P21
rate samples returned 200. The repeats measured a 0.308 ms increase (+7.4%)
on P21. The historical +17.4% baseline penalty did not reproduce locally.
The eviction loop now checks at most eight buckets per new client at capacity.
This bounds the sweep but can reject a newcomer while a refilled bucket
awaits a later sweep. The timings do not establish zero overhead.

## Worker transport

Four HTTP clients posted binary data to `echo_body.php` with the response
size set equal to the request size. Linux supervised workers ran in delegated
cgroup v2 leaves with a 96 MiB ceiling each. Every measured payload request
returned 200.

| Bytes each way | Threaded RPS before → after | Supervised RPS before → after |
| --- | ---: | ---: |
| 512 KiB | 631.45 → 654.81 | 417.86 → 454.08 |
| 1 MiB | 311.20 → 318.97 | 178.26 → 238.17 |

## Verification and remaining work

Formatting passed. Workspace tests and all-target Clippy with warnings denied
passed with the lockfile in default, `ndx`, `ndx-ingress` and
`--no-default-features` configurations. The class overlay fixture matched
PHP 8.4.29. Controls covered 413 for oversized bodies, 503 for exhausted
body leases, 429 for exhausted tokens, truncated and oversized IPC frames,
sandbox denial, cache invalidation and request-local static state.
The Linux supervised-worker test forced a timeout and memory exhaustion under
a 64 MiB ceiling. The worker was replaced and the next request succeeded.

OpenBSD 8.0 still needs native builds, the four verification lanes, workload
measurements and worker recovery checks under `RLIMIT_DATA`. The 48 MiB
minimum above the PHP stack is a configuration guard. Actual headroom depends
on runtime and workload memory use.
