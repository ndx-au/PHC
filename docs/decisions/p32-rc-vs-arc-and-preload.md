# P32 request ownership and compiled preload

## Experiment 3

**Keep Arc for strings and copy-on-write arrays.** Adoption required a repeatable
5–10% improvement on representative allocation-heavy workloads with no memory,
maintenance or isolation regression. The candidate fails the sharing requirement.

### Method

On Linux x86_64 with Rust 1.89.0, run the following from revision `2b06eb3`
with the benchmark script from this decision. Use an empty destination and
a disposable Cargo target directory for the experiment.

```sh
CARGO_BUILD_JOBS=2 python3 scripts/bench-p32-ownership.py results
```

The script builds the same single-thread register VM example twice with
`cargo build --release --locked`. Only disposable source copies are edited.
Both builds use default specialization, one registry, a 60 s checked cache
and fresh isolates. Each process runs one untimed request and three timed
requests. The timer includes isolate construction, execution, output
extraction and destruction. All four outputs must agree across both binaries.

* Warm requests reuse the pinned sandbox authority. The harness asserts
  zero compiled units on every timed iteration.
* Cold requests pin a new authority per isolate, which forces cache misses.
  The harness asserts that compilation occurs on every iteration.

For each workload and policy, discard one warm-up pair and alternate order
over 16 measured process pairs. Each process contributes its median time
and its Linux peak RSS, including startup and compilation. Tables show
medians across processes. Paired change is the median of the 16 Rc/Arc
time ratios minus one. Negative favors Rc. Independent medians and the
paired result can differ in sign. The clone loop copies a 128-byte string
three times per iteration for 50,000 iterations.

### Warm code

| Workload | Arc ms | Rc ms | Paired change | Rc wins / 16 | Arc KiB | Rc KiB |
|---|---:|---:|---:|---:|---:|---:|
| `a2_cow_array` | 26.463 | 25.911 | -0.53% | 8 | 9826 | 9782 |
| `c1_json` | 6.417 | 6.238 | -2.67% | 12 | 10212 | 10234 |
| `a3_cyclic_gc` | 87.812 | 86.105 | -0.92% | 10 | 10260 | 10326 |
| `a1_typed_oop` | 98.995 | 98.760 | -0.60% | 10 | 9236 | 9264 |
| `b1_autoload` | 9.914 | 9.362 | -5.90% | 12 | 11604 | 11554 |
| `clone` | 156.272 | 159.900 | -6.74% | 9 | 9216 | 9256 |

### Cold code

| Workload | Arc ms | Rc ms | Paired change | Rc wins / 16 | Arc KiB | Rc KiB |
|---|---:|---:|---:|---:|---:|---:|
| `a2_cow_array` | 26.882 | 26.889 | +0.50% | 7 | 9892 | 9816 |
| `c1_json` | 6.626 | 6.504 | -2.48% | 11 | 10284 | 10290 |
| `a3_cyclic_gc` | 86.942 | 87.863 | +0.46% | 7 | 10360 | 10304 |
| `a1_typed_oop` | 100.251 | 100.281 | +0.33% | 8 | 9384 | 9342 |
| `b1_autoload` | 52.702 | 52.838 | -2.13% | 9 | 17806 | 17888 |
| `clone` | 148.245 | 164.298 | +7.79% | 4 | 9368 | 9302 |

Only warm autoload and the warm clone loop crossed 5% on the paired
measure. Neither repeated that gain with cold code. The clone result is
particularly noisy. Rc won only 9 of 16 warm pairs and had a higher
independent median. Warm CoW, JSON, cyclic GC and typed OOP improved by
0.53–2.67%. RSS moved in both directions. The trial establishes neither
a broad repeatable speedup nor a consistent memory benefit.

An earlier 16-pair pilot recreated sandbox roots without checking the
compilation counter. Its paired changes in the same row order were
−2.25%, −1.76%, −0.91%, −0.79%, −0.31% and +2.92%. The tables above
use only runs with asserted cache behavior.

<details>
<summary>Per-process medians and peak RSS for 192 pairs</summary>

Odd pairs ran Rc first and even pairs ran Arc first.

```csv
policy,workload,pair,arc_ms,rc_ms,arc_peak_KiB,rc_peak_KiB
warm,a2_cow_array,1,27.606211,25.635895,9620,9840
warm,a2_cow_array,2,25.921041,26.030015,9756,9844
warm,a2_cow_array,3,26.572266,25.792420,9908,9668
warm,a2_cow_array,4,26.510214,26.648013,9720,9808
warm,a2_cow_array,5,26.450443,25.650065,9700,9748
warm,a2_cow_array,6,26.698363,27.322436,9864,9728
warm,a2_cow_array,7,25.962934,26.683846,9912,9944
warm,a2_cow_array,8,26.056701,25.523392,9572,9668
warm,a2_cow_array,9,26.475280,25.481342,10008,9824
warm,a2_cow_array,10,29.294018,25.666803,9932,9868
warm,a2_cow_array,11,25.833116,26.725464,9912,9968
warm,a2_cow_array,12,26.965008,24.954940,9772,9704
warm,a2_cow_array,13,26.556480,26.160798,9816,9808
warm,a2_cow_array,14,25.871430,26.195735,9724,9756
warm,a2_cow_array,15,17.403707,24.833952,9836,9756
warm,a2_cow_array,16,17.144809,27.609348,9852,9688
warm,c1_json,1,6.371680,4.142311,10236,10252
warm,c1_json,2,6.463827,6.312417,10148,10204
warm,c1_json,3,6.615855,6.367384,10448,10352
warm,c1_json,4,6.238707,6.389787,10140,10064
warm,c1_json,5,6.540292,4.988421,10080,10316
warm,c1_json,6,6.463097,6.316753,10296,10344
warm,c1_json,7,6.271246,6.277407,10068,10332
warm,c1_json,8,6.357054,6.114283,10312,10264
warm,c1_json,9,3.185870,5.032417,10436,10092
warm,c1_json,10,6.768819,6.456397,10136,10348
warm,c1_json,11,6.410737,6.555398,9940,10136
warm,c1_json,12,6.273469,6.231564,10244,10152
warm,c1_json,13,6.429731,6.236613,10236,10128
warm,c1_json,14,6.423668,6.155729,10128,10216
warm,c1_json,15,6.276624,6.238769,10524,10136
warm,c1_json,16,6.714102,5.371965,10188,10288
warm,a3_cyclic_gc,1,88.516487,68.276238,10200,10404
warm,a3_cyclic_gc,2,93.602186,70.554196,10132,10404
warm,a3_cyclic_gc,3,87.595677,84.712587,10016,10220
warm,a3_cyclic_gc,4,89.351387,89.165653,10460,10316
warm,a3_cyclic_gc,5,66.413825,75.017381,10472,10336
warm,a3_cyclic_gc,6,88.471167,86.167837,10412,10164
warm,a3_cyclic_gc,7,76.779873,89.420373,10192,10368
warm,a3_cyclic_gc,8,89.627495,88.163729,10140,10140
warm,a3_cyclic_gc,9,83.702290,86.930553,10252,10296
warm,a3_cyclic_gc,10,89.418460,87.168294,10268,10344
warm,a3_cyclic_gc,11,88.029311,85.637998,10292,10164
warm,a3_cyclic_gc,12,84.457198,84.319352,10192,10232
warm,a3_cyclic_gc,13,86.952503,89.918706,10368,10372
warm,a3_cyclic_gc,14,71.528214,85.214409,10052,10408
warm,a3_cyclic_gc,15,86.248947,87.305469,10300,10260
warm,a3_cyclic_gc,16,88.333379,86.042743,10284,10360
warm,a1_typed_oop,1,99.816838,98.751381,9144,9328
warm,a1_typed_oop,2,98.045997,99.353210,9156,9164
warm,a1_typed_oop,3,97.678183,99.708941,9328,9444
warm,a1_typed_oop,4,105.412899,97.579674,9104,9260
warm,a1_typed_oop,5,97.421411,97.967792,9068,9132
warm,a1_typed_oop,6,98.552402,97.446468,9396,9396
warm,a1_typed_oop,7,100.409091,100.276239,9308,9208
warm,a1_typed_oop,8,113.473007,98.853524,9204,9268
warm,a1_typed_oop,9,96.598038,99.771569,9312,9316
warm,a1_typed_oop,10,99.209190,97.802762,9340,9308
warm,a1_typed_oop,11,99.863311,100.088400,9068,9184
warm,a1_typed_oop,12,97.903069,66.288677,9420,9412
warm,a1_typed_oop,13,106.144321,98.347994,9308,9308
warm,a1_typed_oop,14,97.776149,101.181650,9268,9228
warm,a1_typed_oop,15,110.217322,98.678276,9192,9168
warm,a1_typed_oop,16,98.780447,98.768339,9180,9256
warm,b1_autoload,1,9.821112,8.975256,11544,11464
warm,b1_autoload,2,9.707522,9.561800,11668,11724
warm,b1_autoload,3,9.451604,9.482535,11772,11668
warm,b1_autoload,4,9.365760,9.364723,11652,11532
warm,b1_autoload,5,8.770462,9.359306,11740,11500
warm,b1_autoload,6,10.253567,8.962802,11476,11620
warm,b1_autoload,7,10.602649,9.781918,11668,11568
warm,b1_autoload,8,12.707112,9.379381,11404,11668
warm,b1_autoload,9,10.024442,9.443520,11556,11452
warm,b1_autoload,10,10.157173,9.180942,11688,11548
warm,b1_autoload,11,9.619137,9.182544,11348,11552
warm,b1_autoload,12,9.834115,9.244440,11492,11696
warm,b1_autoload,13,11.480136,9.221403,11780,11496
warm,b1_autoload,14,9.994330,10.763334,11452,11536
warm,b1_autoload,15,11.913667,8.954794,11768,11556
warm,b1_autoload,16,9.381943,11.634886,11544,11592
warm,clone,1,135.195621,159.935686,9528,9308
warm,clone,2,188.318441,159.863526,9476,9072
warm,clone,3,146.081154,102.989234,9168,9256
warm,clone,4,149.594428,169.631227,9340,9228
warm,clone,5,141.051810,152.628879,8972,9340
warm,clone,6,170.695106,157.872424,9144,9072
warm,clone,7,169.751040,132.961281,9276,9292
warm,clone,8,174.659460,134.322545,9108,9224
warm,clone,9,180.876360,166.896650,9256,9252
warm,clone,10,140.522406,167.658543,9156,9068
warm,clone,11,132.082839,163.734733,9176,9276
warm,clone,12,170.873806,160.660139,9116,9288
warm,clone,13,151.954175,108.542047,9404,9320
warm,clone,14,160.590726,163.810513,9132,9232
warm,clone,15,116.072393,142.842333,9608,9256
warm,clone,16,182.666901,161.148795,9488,9324
cold,a2_cow_array,1,26.963864,25.725613,9972,9832
cold,a2_cow_array,2,27.274685,27.427690,9904,9872
cold,a2_cow_array,3,26.341215,25.640746,10004,10004
cold,a2_cow_array,4,26.288063,28.193370,10108,9832
cold,a2_cow_array,5,26.879616,27.067321,9692,9976
cold,a2_cow_array,6,26.883751,26.999342,10128,10088
cold,a2_cow_array,7,27.064409,25.693020,9968,9976
cold,a2_cow_array,8,26.683134,26.995722,9896,9884
cold,a2_cow_array,9,26.815794,26.781932,9924,9800
cold,a2_cow_array,10,28.083453,29.091402,9632,9660
cold,a2_cow_array,11,26.132534,26.769077,9800,9700
cold,a2_cow_array,12,27.427061,31.839523,9800,9784
cold,a2_cow_array,13,26.430270,26.178823,9524,9608
cold,a2_cow_array,14,26.543466,26.460562,9888,9640
cold,a2_cow_array,15,27.247287,27.853304,9592,9792
cold,a2_cow_array,16,27.235045,25.554489,9716,9776
cold,c1_json,1,6.747426,6.780903,10116,10244
cold,c1_json,2,6.593139,6.509689,10368,10320
cold,c1_json,3,6.659456,6.444301,10244,10364
cold,c1_json,4,6.590784,6.536741,10284,10344
cold,c1_json,5,6.509171,6.558778,10568,10304
cold,c1_json,6,6.530591,7.794860,10048,10276
cold,c1_json,7,6.532462,6.541336,10588,10240
cold,c1_json,8,6.582809,6.431448,10500,10184
cold,c1_json,9,6.834093,6.411461,10284,10216
cold,c1_json,10,6.824866,6.392332,10192,10316
cold,c1_json,11,7.135783,6.479247,10200,10216
cold,c1_json,12,6.868669,6.440881,10352,10268
cold,c1_json,13,6.690089,6.498317,10584,10304
cold,c1_json,14,6.546153,6.629488,10228,10372
cold,c1_json,15,6.589551,6.414407,10504,10412
cold,c1_json,16,12.672454,6.597300,10132,10196
cold,a3_cyclic_gc,1,86.046904,86.681203,10408,10412
cold,a3_cyclic_gc,2,83.810506,89.856877,10132,10268
cold,a3_cyclic_gc,3,93.584863,57.961957,10436,10324
cold,a3_cyclic_gc,4,86.505051,86.668847,10292,10408
cold,a3_cyclic_gc,5,86.600615,74.854171,10456,10264
cold,a3_cyclic_gc,6,85.555758,88.848639,10304,10452
cold,a3_cyclic_gc,7,86.784454,92.783333,10436,10248
cold,a3_cyclic_gc,8,90.620643,87.171072,10332,10268
cold,a3_cyclic_gc,9,89.713829,88.253832,10376,10208
cold,a3_cyclic_gc,10,89.158167,81.500312,10384,10368
cold,a3_cyclic_gc,11,88.092715,92.699702,10300,10176
cold,a3_cyclic_gc,12,86.449466,87.472789,10452,10460
cold,a3_cyclic_gc,13,87.099687,97.227185,10312,10400
cold,a3_cyclic_gc,14,86.183378,86.032231,10516,10436
cold,a3_cyclic_gc,15,104.639141,88.901740,10344,10284
cold,a3_cyclic_gc,16,87.882751,92.411894,10304,10276
cold,a1_typed_oop,1,96.421594,99.512044,9440,9416
cold,a1_typed_oop,2,107.807466,99.833018,9372,9272
cold,a1_typed_oop,3,105.868718,101.313739,9216,9488
cold,a1_typed_oop,4,98.945438,99.879699,9424,9328
cold,a1_typed_oop,5,99.419530,100.342695,9516,9344
cold,a1_typed_oop,6,99.388720,100.215150,9424,9380
cold,a1_typed_oop,7,102.251496,102.076662,9496,9340
cold,a1_typed_oop,8,66.506591,65.398038,9448,9444
cold,a1_typed_oop,9,66.116625,100.762023,9440,9192
cold,a1_typed_oop,10,101.733704,100.219838,9396,9416
cold,a1_typed_oop,11,101.143216,100.380488,9308,9444
cold,a1_typed_oop,12,101.492723,104.943993,9108,9272
cold,a1_typed_oop,13,101.083440,98.186245,9336,9240
cold,a1_typed_oop,14,64.127401,99.269544,9244,9244
cold,a1_typed_oop,15,104.619035,101.407002,9232,9276
cold,a1_typed_oop,16,98.357989,100.868070,9068,9440
cold,b1_autoload,1,51.263455,55.216719,17796,17704
cold,b1_autoload,2,53.305018,49.680782,17980,17868
cold,b1_autoload,3,56.299139,53.020299,17852,17888
cold,b1_autoload,4,68.568682,54.446343,17768,17952
cold,b1_autoload,5,52.068271,52.654897,17812,17768
cold,b1_autoload,6,53.171789,50.498310,17800,17912
cold,b1_autoload,7,48.287584,37.517133,17856,17888
cold,b1_autoload,8,54.653214,53.561623,17908,17956
cold,b1_autoload,9,52.232683,52.250105,17736,17964
cold,b1_autoload,10,51.914551,53.455514,17988,17848
cold,b1_autoload,11,50.546705,51.601693,17684,17824
cold,b1_autoload,12,53.820613,52.603725,18040,17932
cold,b1_autoload,13,56.974246,52.300929,17956,17852
cold,b1_autoload,14,50.929524,56.039952,17672,18056
cold,b1_autoload,15,56.211870,53.108686,17584,17836
cold,b1_autoload,16,52.052805,54.642959,17708,17908
cold,clone,1,118.625374,171.462119,9364,9344
cold,clone,2,180.566136,136.558276,9560,9236
cold,clone,3,177.372562,158.224283,9360,9380
cold,clone,4,143.362177,154.554757,9448,9356
cold,clone,5,162.315770,164.165222,9200,9336
cold,clone,6,156.212875,164.902890,9300,9284
cold,clone,7,137.514658,154.816505,9408,9268
cold,clone,8,98.971443,166.042511,9304,9388
cold,clone,9,141.126900,169.136524,9352,9260
cold,clone,10,182.727748,169.853351,9180,9240
cold,clone,11,190.425814,135.521800,9540,9328
cold,clone,12,166.986141,169.126497,9520,9316
cold,clone,13,143.920510,164.064759,9412,9272
cold,clone,14,152.569377,164.429906,9372,9288
cold,clone,15,111.364213,159.710675,9340,9456
cold,clone,16,138.869115,164.521736,9652,9228
```

</details>

### Sharing and conversion costs

The trial gives Rc an optimistic single-thread cost. `FrozenString` aliases
`PhpString`, frozen array keys contain strings, and verified chunks still
hold `PhpValue` constants alongside the frozen pool. Replacing the pointers
directly makes both `FrozenValue` and `CompiledUnit` lose `Send + Sync`.
Rust also rejected the process-wide fiber return chunk with E0277. The
benchmark uses a thread-local return chunk and omits the sharing assertions
and the Send bounds on resources, extension state and callback continuations
in the disposable runner. It keeps frozen array ownership atomic.

The next compiler control failed at both SQLite registration sites.
`rusqlite` requires Send closures for scalar functions and collations, and
the callback state can hold the isolate. The benchmark excludes both
registrations from **both** disposable builds and aborts if either path is
used. None of these six workloads uses a database. Shipping Rc would also
require a new SQLite callback bridge.

Shipping that runner would break shared code publication. Keeping the server
contract would require separate shareable representations for strings,
keys and bytecode operands, with conversions at request boundaries. The
timings charge none of that extra work. No production sharing guarantee
or value layout changes as a result of the trial.

## Warm HTTP autoload

Build the production CLI with `CARGO_BUILD_JOBS=2 cargo build --release --locked`
and run `python3 scripts/bench-p32-preload.py /path/to/phc`. These are
loopback HTTP round trips with one PHP worker and one persistent connection.
Each of five rounds rotates the four modes, starts a fresh server for each
mode, warms it with five requests, and times 31 more. The result is the
median of the five round medians, with 155 timed requests per mode. Every
response returned 19900. The script waits for the source timestamps to
settle before starting. The 2,000 ms sample fits within one TTL window.

| Validation | TTL ms | Preloaded classes | Median ms | Stats/request | Opens/request | Units compiled/request | Function compile attempts/request |
|---|---:|---:|---:|---:|---:|---:|---:|
| Checked | 0 | 0 | 24.641 | 201 | 201 | 0 | 0 |
| Checked | 2000 | 0 | 11.321 | 0 | 0 | 0 | 0 |
| Immutable | — | 0 | 10.428 | 0 | 0 | 0 | 0 |
| Immutable | — | 200 | 6.090 | 0 | 0 | 0 | 0 |

Stats and opens are deltas of the sandbox counters for source validation.
They exclude ambient routing metadata in checked mode and do not measure
all system calls. A TTL hit can go stale until expiry. Immutable dispatch
uses an in-memory route table and verified units even after removal of the
document root. Preloading runs the 200 class definitions in the isolate,
so PHP skips dynamic autoload callbacks. The compilation counters cover
both entry units and function lowering.

### Release controls

* HTTP and FastCGI reject new PHP files. Include returns false and require
  fails on an unknown member. Failed compilation and a symlink substitution
  preserve the active generation. A held request includes G1 after another
  request has already served G2. Ingress also retains a removed handler
  after a failed reload.
* The dedicated counter test removes the document root and checks index
  and PATH_INFO requests. Each sees a fresh static counter. The supervised
  replacement test edits a script and removes its preload before inducing
  timeout and memory failures. The parent supplies the pinned sources to
  replacement children. This costs a retained copy of source in the parent
  and compilation in each new child.
* Explicit 4 MiB threads cover 2,500 calls, 1,100 nested callbacks, 500
  parked fibers and 15,000-level packed and mixed freeze, thaw and drop.
  The 8 and 4 MiB runs reject 500 and 2,000 nested syntax constructs and
  exercise deep JSON, serialization, DOM, XPath, regex, SQLite and GD.
  The parser and bytecode compiler check 1 MiB of stack growth. JSON
  observes the isolate stack budget even with an oversized depth argument.
  XPath rejects more than 32 nested delimiters or comments.
* The default stack is 4 MiB. OpenBSD validation reserves another 48 MiB
  under the process data limit. The 52 MiB minimum follows from the configuration check.
  Actual working sets will vary. Linux cgroup v2 tests cover worker recovery
  and session locking. These local results do not certify other systems
  or live framework deployments.

### Local verification

Formatting and Clippy with warnings denied passed. Workspace tests passed
437 in the default lane, 452 with `ndx`, 458 with `ndx-ingress` and 425
without default features. Each lane had ten ignored tests and zero failures.
Both specialization settings passed 15/15 PHPT cases, 99/99 compatibility
fixtures with disposable MariaDB and PostgreSQL, and all five differential
scripts against PHP 8.4.29. The session suite preserved 40 of 40 locked
increments and lost an update in the unlocked control. Supervision passed
in both checked and immutable modes.
