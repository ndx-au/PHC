# P31 unified VM and interpreter retirement

## Decision

Every executable body in a compiled unit must lower to verified register code. A lowering failure rejects the unit, even for an unused function. Parsing still supplies declarations, source locations and syntax diagnostics. Dynamic evaluation builds a new verified unit. Default and reflection expressions also pass through the compiler and verifier. There is no production AST execution path or separate integer method interpreter.

The dispatcher records a native callback's context, destination, resume PC and PHP frame depth. Both returns and throws resume the waiting continuation. Native code keeps intermediate PHP values in traceable context slots. A synchronous adapter remains for callers outside the resumable dispatcher.

Fiber switching exchanges register windows, call frames, pending transfers and native continuations. The scheduler keeps waiting parents on a heap stack. Fibers create zero OS threads and use no command channels. Closing an abandoned fiber unwinds its pending finally blocks.

The collector traces live execution state and follows parked stacks through their owning fibers and generators. Weak map values become reachable through live keys. Quota checks read incremental backing allocation charges, container capacities and resource estimates. Shared buffers are charged once until a copy-on-write split. These charges measure request storage. Process RSS also includes allocator and runtime overhead.

For a verified single-field integer update, the method cache checks receiver layout, slot, argument and arithmetic before writing. A failed guard leaves the field untouched for general register dispatch. The cache belongs to the request.

## Controls

- A 4 MiB host stack handled 1,100 nested `array_map` calls and 1,100 throwing `call_user_func` calls. The outer catch and finally both ran. Separate release probes exercised 1,001 levels of regex replacement, filtering, reduction and destruction.
- A 4 MiB host stack parked 500 fibers simultaneously inside native callbacks, then resumed all of them. The test checks current-fiber identity, return sums, nested switches, throw and abandoned-fiber cleanup. The same script took 63.27 ms in the release CLI including startup, median of five runs after warmup. Thread sampling saw two CLI threads total during the 500-fiber run. Another control nested 550 fiber starts.
- Weak references to cycles survived collection while held by suspended fiber registers, generator registers or a partial map result. Each became empty after completion and collection.
- At 8 MiB, concatenation, packed and mixed arrays, cyclic objects, parked fibers and generators each produced a memory-limit fatal. Separate 8 MiB CLI runs confirmed the last five cases without large string payloads.
- All 170 lowering probes compiled to verified code, including 55 generated sources. Release layout checks measured 16 bytes each for strings, values, array keys and variable slots, 48 bytes for arrays and 56 bytes for objects.
- Both specialization settings passed all 15 PHPT cases and the operator, offset, native value, layout and P30 VM comparisons against PHP 8.4.29.

## Release timings

Linux x86_64, Rust 1.89.0, locked release builds. Each comparison used `scripts/bench-p30-vm.py` with one warmup pair and 11 measured pairs, alternating launch order and checking identical output. Times are median elapsed milliseconds including CLI startup. Each P31 column belongs to its own paired run. Negative deltas indicate less time.

| Workload | 82db268 | P31 | Change | 2013a46 | P31 | Change |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| a1_typed_oop | 125.759 | 111.750 | -11.1% | 134.743 | 111.922 | -16.9% |
| a1_untyped | 140.117 | 94.632 | -32.5% | 95.046 | 92.112 | -3.1% |
| a2_cow_array | 42.243 | 39.935 | -5.5% | 39.759 | 39.862 | +0.3% |
| a3_cyclic_gc | 92.612 | 108.987 | +17.7% | 108.251 | 107.944 | -0.3% |
| c1_json | 21.155 | 21.698 | +2.6% | 20.856 | 20.843 | -0.1% |
| b1_autoload | 53.114 | 62.333 | +17.4% | 63.500 | 61.349 | -3.4% |

Typed dispatch improved against both baselines. Cyclic collection and autoload remained slower than the older baseline. The sub-percent changes against P30 for arrays, GC and JSON are too small to establish a trend from this run.
