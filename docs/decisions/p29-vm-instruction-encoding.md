# P29 decision on VM instruction encoding

**Accepted for M14. Use three-address register instructions.**

## Reproduction and scope

Run `CARGO_BUILD_JOBS=2 cargo test --release --locked -p phc-vm --lib compare_encodings -- --ignored --nocapture` twice. Linux x86_64, Rust 1.89.0, shared host. The ignored test uses the same lowered statements, branch labels, validation, arithmetic helper (including overflow promotion and zero-divisor controls), allocation strategy, explicit frames, and limit checks on taken back edges and calls. It compares final values. Each batch drops a warm-up pair and alternates first position for 12 pairs. Compilation measures 2,000 builds per sample including verification and disposal, excluding parsing. Time deltas are medians of paired register/stack ratios minus one.

Both machines use local forms for literals, counter branches, calls, returns and field access. Arithmetic uses two loads, an operation and a consuming store on the verified stack versus one register operation. Both have five locals and the stack needs two temporary slots. The test isolates operand traffic. It uses a single linked receiver with a statically known method, a shared array/string helper (packed read, mixed lookup, copy, update and append), and binary Fibonacci recursion. It excludes dynamic linking, general register allocation, GC and argument binding. Results are prototype costs, not application speedups.

## Results

Each cell gives stack / register for batch one. Code bytes are live instructions per function (entry then method). Memory gives peak live frame and value bytes, then allocated code vector capacity including inner headers. Both exclude common heap payloads and allocator bookkeeping.

| Workload | Instructions | Code B/fn | Compile µs | Execute ms | Frames B | Code RAM B | Paired Δ batches 1, 2 |
|---|---:|---:|---:|---:|---:|---:|---:|
| untyped_loop | 1499999 / 600002 | 78 / 56 | .377 / .248 | 27.05 / 17.47 | 144 / 112 | 120 / 88 | −36.7%, −34.0% |
| typed_oop | 800002 / 560002 | 30+42 / 40+32 | .418 / .289 | 15.68 / 12.75 | 288 / 224 | 144 / 144 | −18.5%, −16.0% |
| cow_array_str | 180002 / 90002 | 48 / 40 | .296 / .281 | 36.36 / 35.82 | 144 / 112 | 72 / 88 | −1.2%, −5.3% |
| call_recursion | 880975 / 463672 | 102 / 64 | .407 / .229 | 15.82 / 10.71 | 3312 / 2576 | 216 / 88 | −32.3%, −32.6% |

Treat COW timing as inconclusive given pair variance and the 16 B capacity increase. Three repeatable double-digit wins, fewer instructions throughout, no aggregate code growth per workload and lower measured build costs justify registers. Straight-line temporary numbering requires no global allocator. Retaining transitional compiler IR costs extra memory until legacy consumers retire.

## Contract for P29 through P31

* A PC indexes one instruction in a flat array. Each record has a typed opcode with immediate payload and unsigned frame-relative dst, a, b operands. Use u32 indices in production for combined local and temporary ranges. Source lines are parallel. The prototype's narrower fields are workload bounds. No serialized Rust ABI.
* Locals including parameters occupy the prefix. Temporaries follow in evaluation order. Binary operations read a and b before writing dst. Calls address a contiguous argument range with an optional preceding receiver. P29 may derive operands from verified stack IR once, retaining IR for diagnostics and legacy specialization. Fuse local arithmetic where control flow permits.
* Constant and dynamic name operands index the body's slice of the frozen unit pool. Static symbol and declaration references use unit-local indices. Keep request handles out of code. Bind dependencies in the isolate.
* P30 pushes heap VmFrame records (function, pc, base, return_slot, receiver, scope) over contiguous value windows. Return releases the window and writes the caller destination. Check budgets at calls and back edges. P31 traces and suspends these frames and removes fallback ASTs.
* Before publication check every opcode, aligned PC, local, register, argument range, constant, symbol and declaration index. Check stack IR underflow, maximum depth and equal heights at joins before assigning temporaries. Reject fallthrough past the end. Protected ranges are nonempty half-open PC intervals with valid catch or finally destinations outside the protected interval. Unsupported syntax stays explicit fallback during migration.
