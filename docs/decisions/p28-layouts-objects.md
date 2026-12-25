# P28 class layouts and object storage

## Decision

Keep names in the parsed unit and dynamic keys on the object. Each unit admits up to 4,096 symbols, function templates and capture specifications per table. Overflow bypasses caching. Only integer identity counters are process-wide. A script owns its link table, and file contexts refer back to it weakly. The cache key includes the generation, declaration, parent, ordered traits and interfaces. Temporary anonymous declarations and enum case installation bypass link reuse.

Declared properties use fixed positions in inheritance order. Private names include the declaring class. A typed property keeps its position through initialization and unset. Dynamic slots retain insertion order. Both kinds store references directly. The collector follows the reference cell, while a type constraint alone cannot keep the owning object alive. Static writes, evaluated defaults and constants stay in the request. Native constants and class defaults freeze at registration and materialize on lookup.

The native adapter accepts existing synchronous results. A callback request carries positional and named arguments and a continuation that receives the full call result, including writebacks or a signal. Dispatch still runs synchronously. Suspended VM frames remain P31 work.

## Release measurements

Linux x86_64, Rust 1.89.0, two build jobs. The historical workloads are absent from this checkout. These reconstructions use P27's 5,000 string keys with half changed after copy, 500 JSON rows, and 4,000 pairs of mutually referencing objects with one declared property each. These are in-process VM measurements, excluding startup, registry construction and transport. They cannot be compared directly with FastCGI latency.

Run from the repository root with an absolute disposable target directory and temporary directory.

```sh
export CARGO_BUILD_JOBS=2
python3 scripts/bench-p28-layouts.py results --build before 70b6b3a
python3 scripts/bench-p28-layouts.py results --build after HEAD
python3 scripts/bench-p28-layouts.py results --runs 51
```

The script instruments disposable source archives, builds locked release examples without default features, checks results and saves raw samples. Each process uses a fresh isolate. One warmup per case and revision precedes 51 alternating pairs. Tables show separate medians, so component medians need not sum to the median total.

| Inline bytes | 70b6b3a | P28 |
| --- | ---: | ---: |
| String field | 8 (Arc) | 16 (PhpString) |
| PhpValue | 16 | 16 |
| ArrayKey | 16 | 16 |
| VarSlot | 16 | 16 |
| PhpArray | 160 | 48 |
| PhpObject | 296 | 56 |

These sizes exclude heap allocations. Objects now share one layout, allocate a boxed slice for declared slots and allocate extras only when needed. The property states distinguish uninitialized, explicitly unset, value and reference.

### Timing boundaries

For arrays and JSON, PHP `hrtime(true)` delimits the three inner stages. The total includes parsing, dispatch, output and object arena drop. For cycles the harness checks that exactly 8,000 objects were reclaimed. Graph build is the residual execution time after subtracting collector intervals, so it includes PHP loop, unset, dispatch and instrumentation overhead. Root discovery ends after pushing roots. Marking includes the weak-key fixed point. Candidate discovery scans unreachable objects and builds the destructor queue. The execution interval includes the resurrection check. This fixture has no destructors, so this measures the empty queue path. Sweep includes dropping reclaimed objects, weak cleanup and accounting. The final interval drops the remaining arena allocation. There is no separate compaction pass.

| Workload and stage, ms | 70b6b3a | P28 |
| --- | ---: | ---: |
| a2 build | 10.130680 | 10.106455 |
| a2 copy and update | 5.315380 | 5.614047 |
| a2 sums | 0.327943 | 0.423903 |
| **a2 total** | **16.450663** | **16.369070** |
| c1 build rows | 2.376627 | 2.466394 |
| c1 encode | 0.289033 | 0.329301 |
| c1 decode and count | 2.124673 | 1.538127 |
| **c1 total** | **5.083301** | **4.597486** |

| a3 cyclic GC stage, ms | 70b6b3a | P28 |
| --- | ---: | ---: |
| Allocation and graph build | 52.487683 | 43.417145 |
| Root discovery | 0.003832 | 0.004277 |
| Mark and trace | 0.007412 | 0.006850 |
| Cycle candidates and destructor queue construction | 1.579542 | 1.009920 |
| Destructor execution and resurrection check | 0.000265 | 0.000285 |
| Sweep and reclaim | 0.934783 | 0.450801 |
| Arena drop | 0.295229 | 0.111667 |
| **Total** | **55.059962** | **46.964247** |

The final run with Cargo idle showed 14.7% lower cycle latency and 9.6% lower JSON latency. Graph construction still dominates a3. JSON decoding improved while encoding cost increased. Treat a2 as flat. Its median fell by 0.5% here but rose by 2.4% in an initial 21-pair run (21.942 to 22.458 ms). In that first run a3 fell from 53.832 to 40.829 ms and c1 from 4.665 to 3.588 ms. Both comparisons include all M13 changes since the baseline. Neither isolates the effect of a single representation change.

## Correctness controls

- The VM test `conditional_parent_alias_is_linked_per_dependency` runs true, false and true again with one cached script and one sandbox identity. It verifies parent and child identity changes, matching layout reuse, inherited method results and fresh static values.
- Run `python3 scripts/verify-layouts.py path/to/phc` with PHP 8.4 available. Seven comparisons cover private shadowing, protected keys, trait and typed slot order, foreach, array casts, JSON, serialization, debug output, readonly and magic access, dynamic insertion order, typed aliases through clone and unset, and references across projections.
- The cycle comparison checks destructor order, resurrection, a live weak key and subsequent WeakMap cleanup. The VM suite also covers bounded capture analysis, direct tracing and registration failures for request-local handles.
