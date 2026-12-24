# Application profile: is bytecode worthwhile?

**Date:** 2026-11-15  
**Binary:** `target/release/phc` (post-M1 rebuild)  
**Method:** `perf record -F 99 -g` on a live isolate-mode server while issuing
warm HTTP requests against the preserved Drupal SQLite fixture; plus CLI
microbenchmarks vs host PHP 8.4.

This is a decision record for ROADMAP M2, not a capacity forecast or PHP-FPM
comparison.

## Warm request shape (Drupal SQLite fixture)

Approximate wall times observed while profiling (loopback, authenticated where noted):

| Path | Notes | Typical warm latency |
|------|-------|----------------------|
| `/` | anonymous front | ~0.2–4 s (cold spike higher) |
| `/admin/structure/types` | authenticated | ~3–5 s |
| `/node/1` | authenticated content | ~4–7 s |

WordPress was also exercised; its `perf` capture targeted a replaced binary
image (`phc (deleted)`), so symbolization is unreliable. Drupal samples below
are authoritative for the decision.

## CPU sample buckets (Drupal, self time)

~4k `cycles` samples over ~45 s of mixed front/admin/node load:

| Hotspot | Approx. self | Role |
|---------|-------------:|------|
| `RequestIsolate::estimate_memory` | ~17% | Per-isolate `memory_limit` metering (iterative walk) |
| `reference_snapshot` | ~5% | CoW / reference safety on array writes |
| `malloc` / `cfree` | ~7% | Allocator traffic |
| SipHash / `hash_one` / `HashMap::insert` | ~7% | Hashing in metering and maps |
| `contains_yield_expr` | ~1.3% | Language analysis during execution setup |
| `RequestIsolate::eval` (expression walker) | ~0.5% | Visible AST dispatch |

Unresolved frames and inlined callees absorb the remainder. The demangled AST
walker is **not** the dominant named cost on this application mix.

## Microbenchmarks (CLI)

Same machine; median of five runs:

| Workload | PHP 8.4 | PHC release | Ratio |
|----------|--------:|------------:|------:|
| AST-heavy arithmetic loop (200k iters) | 0.16 s | 0.80 s | PHC ~5× slower |
| Native-heavy `md5` loop (5k iters) | 0.07 s | 0.05 s | PHC competitive |

Interpretation: a bytecode / threaded-code engine could shrink the AST-heavy gap
in isolation. On the dogfood app profile, that gap is not where cycles go today.

## Decision

**Do not implement a bytecode VM for M2.**

Rationale:

1. Representative Drupal load is dominated by **memory metering**, **reference
   snapshots**, hashing and allocation — work bytecode would not remove.
2. Visible AST `eval` self-time is under one percent of samples.
3. Near-term wins: reduce how often / how deeply `estimate_memory` runs, tighten
   `reference_snapshot` call sites (already improved for theme JSON), and cut
   unnecessary HashMap traffic.
4. Revisit bytecode only if a later profile — after metering/reference work —
   shows demangled AST evaluation dominating warm dogfood requests.

## Reproduction

```bash
# Terminal A: serve preserved Drupal fixture
target/release/phc serve scratch/drupal-standard/phc.toml

# Terminal B: record while generating warm traffic
sudo perf record -F 99 -g -p "$(pidof -s phc)" -o /tmp/phc-drupal.perf.data -- sleep 45
# … HTTP loop against /, /admin/structure/types, a known node …
sudo perf report -i /tmp/phc-drupal.perf.data -f --stdio --no-children -n
```

CLI microbenches used disposable `/tmp/ast_heavy.php` and `/tmp/native_heavy.php`
(arithmetic loop vs repeated `md5`).
