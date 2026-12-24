# P27 PHP string representation

**Keep the 14-byte inline representation.** The sum of the five workload medians fell 3.9% with equal run counts. Both batches favored SSO for COW, JSON and short strings.

## Layout

Measured on Linux x86_64 with Rust 1.89.0. The baseline uses the type definitions from `70b6b3a`. The candidate uses the P27 diagnostic build. Sizes exclude pointed-to allocations.

| Type | Before (bytes) | After (bytes) |
|---|---:|---:|
| String payload | 8 (`Arc<String>`) | 16 (`PhpString`) |
| `PhpValue` | 16 | 16 |
| `ArrayKey` | 16 | 16 |
| `VarSlot` | 16 | 16 |
| `PhpArray` | 160 | 48 |

The four 16-byte sizes are compile-time invariants on 64-bit targets. The array header has an 80-byte ceiling. Packed arrays hold a vector directly. Boxing the mixed map keeps its header out of packed arrays. Reference metadata is allocated on first binding.

## Experiment 2

Run `python3 scripts/bench-p27-sso.py <new-output-directory>` with PHP 8.4 installed. Repeat with the same output directory and `--measure-only --seed 28` (initial seed 27). The harness builds the default CLI three times in one temporary source copy with `--release --locked` and two build jobs. The heap control substitutes a thin `Arc<Vec<u8>>` and adjusts only its string size assertion. The VM, extensions, array storage and inputs are identical.

The historical scripts are absent from this checkout. These are reproducible CLI reconstructions, so the times cannot be compared directly with earlier FastCGI measurements. The cases cover 5,000 string keys copied and half updated, 500 JSON rows encoded and decoded, 200 autoloaded class files, 10,000 short concatenations and a composite of autoloading, 1,000 product records, COW, JSON and hashing.

### Construction histogram

A separate instrumented SSO run counts fresh constructors, excluding clones, with each owned vector counted once. Inline rate is the fraction starting at 0–14 bytes. Promotions count subsequent appends crossing the boundary. CLI initialization is included.

| Workload | 0 | 1–7 | 8–14 | 15–31 | ≥32 | Inline | Promotions |
|---|---:|---:|---:|---:|---:|---:|---:|
| `a2_cow_array` | 2 | 7,521 | 34 | 42 | 6 | 99.4% | 0 |
| `c1_json` | 2 | 4,030 | 32 | 42 | 7 | 98.8% | 0 |
| `b1_autoload` | 2 | 225 | 431 | 243 | 206 | 59.4% | 100 |
| `short` | 2 | 10,022 | 30 | 42 | 6 | 99.5% | 0 |
| `composite` | 2 | 1,237 | 435 | 243 | 208 | 78.8% | 1,100 |

### Median wall time

Every output matched PHP 8.4.29. Each of two batches included three warmups per binary and case, then 40 randomized pairs with each binary running first 20 times. The table reports pooled medians across 80 runs per binary and the two separate batch deltas. Measurements include process startup, parsing and execution. Negative deltas mean less elapsed time with SSO.

| Workload | Heap (ms) | SSO (ms) | Change | Batch changes | SSO wins / 80 |
|---|---:|---:|---:|---:|---:|
| `a2_cow_array` | 43.887 | 41.059 | -6.4% | -7.4% / -6.3% | 73 |
| `c1_json` | 21.830 | 19.638 | -10.0% | -9.5% / -11.0% | 76 |
| `b1_autoload` | 49.007 | 49.613 | +1.2% | +1.0% / +2.1% | 31 |
| `short` | 31.885 | 28.877 | -9.4% | -9.2% / -9.8% | 76 |
| `composite` | 67.184 | 66.190 | -1.5% | -2.7% / -0.5% | 52 |

Autoload had the lowest inline rate and a small, repeatable slowdown. The composite gain narrowed in the second batch. The 0.606 ms autoload cost was smaller than the savings on each of the other four workloads, including the composite with 1,100 promotions. The short-string gain fell below the provisional 15–35% target. These timings support the representation choice on this mix only.

## Correctness controls

Both representations passed `scripts/verify-native-values.py` against PHP 8.4. It checks aliasing, self-append, RHS rebinding, byte offsets, literal escapes, invalid UTF-8, binary extension results, array promotions, numeric keys, append position after unset, cursor movement and references. Unit tests also cover representation-independent hashing, borrowing, rejected frozen handles and references, and 15,000-level packed and mixed freeze, thaw and drop on a 4 MiB stack.
