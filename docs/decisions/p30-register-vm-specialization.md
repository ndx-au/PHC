# P30 register dispatch and guarded specialization

## Execution model

The compiler uses the P29 stack IR to assign three-address register operands once.
The dispatcher runs the resulting verified instructions. A PHP call saves its
resume PC, return register, invocation and unwind state in a heap frame. The
caller window moves to a contiguous isolate-owned vector of variable slots.
Restoring a caller drains the vector back to its saved base. The active window
uses a reusable value vector. The corresponding PHP call frame owns reference
bindings and receiver and scope information.

A suspended generator keeps its register window, PHP frame, pending transfers,
yield destination and delegation state. A protected transfer to a catch or
finally block leaves its exception, return value or branch destination in the
isolate. A transfer out of a finally block can supersede an earlier transfer.
Native extensions and runtime helpers can still enter the VM through callbacks.

## Guards and isolation

The request owns three direct-mapped tables, each limited to 128 entries.
A site contains the unit ID, instruction array identity and PC. Name checks
protect dynamic calls. Function entries check the request function table
generation. Property entries guard on class layout and caller scope, and
reference slots and absent values use normal property semantics. Method entries
guard on layout identity. Cloning an isolate starts with empty tables.
No cache entry or request-local object belongs to a compiled unit.

Integer operations use checked arithmetic and fall through to the PHP operator
on a miss. A straight-line integer method uses the same verified register code
and commits the candidate field value only after every guard has succeeded.
A failed guard can therefore use the ordinary method body without replaying a
write. Set `PHC_DISABLE_SPECIALIZATION=1` to run the same instructions with
the guarded paths and tables disabled.

## Reproduction

Build the CLI at each revision with `CARGO_BUILD_JOBS=2 cargo build --release --locked -p phc-cli`.
Keep separate binaries and run `python3 scripts/bench-p30-vm.py BEFORE AFTER`.
The runner drops one warm-up pair, alternates execution order for eleven pairs,
and checks that both binaries produce identical nonempty output and no stderr.
The table reports median wall time per fresh CLI process in milliseconds, including
startup and compilation. The percentage is the ratio of medians minus one.
Lower is faster. The host is a shared Linux x86_64 system.

The two A1 loops are defined in the runner and use 200,000 iterations each.
The COW, JSON and autoload workloads come from the P27 runner and cyclic
collection comes from the P28 runner. These are CLI workload measurements.
They do not isolate the cost of a cache hit or predict server throughput.

## Release comparison with 82db268

Rust 1.89.0, locked dependencies, specialization enabled. All six output
checks passed on every run.

| Workload | 82db268 ms | P30 ms | Change |
|---|---:|---:|---:|
| a1_typed_oop | 126.331 | 139.712 | +10.6% |
| a1_untyped | 140.032 | 95.100 | −32.1% |
| a2_cow_array | 40.116 | 38.321 | −4.5% |
| a3_cyclic_gc | 92.223 | 105.929 | +14.9% |
| c1_json | 20.095 | 20.170 | +0.4% |
| b1_autoload | 53.281 | 61.952 | +16.3% |

The untyped integer loop showed the largest gain. The typed method loop,
cyclic collection and autoload regressed. An earlier register build constructed
argument paths even on a guarded integer method hit. Recording the local index
and delaying path construction until needed, together with direct scalar
operations, reduced that loop's median from 240.496 ms to 139.712 ms.
The two changes were measured together. Treat small differences such as the
JSON delta as inconclusive on a shared system.

## Controls

Build the compile-only checker with `cargo build --locked -p phc-vm --example check_lowering`.
Run `python3 scripts/check-p30-lowering.py PHC CHECKER` from the repository root
to check the syntax fixture, compatibility scripts, PHPT file sections and
generated PHP programs. Each unit must report zero fallback bodies.
Run `python3 scripts/verify-p30-vm.py PHC` for the three-way PHP 8.4.29,
specialized and unspecialized stdout, stderr and exit status comparisons.
The AST witness in the operator and offset suites is explicitly selected
with `PHC_FORCE_AST_CONTROL=1` and `--operator-report`.

The release comparison passed all 20 differential groups and 15 PHPTs in
both modes. The checker reported zero fallback bodies for all 170 inputs
(99 compatibility files, 15 PHPT bodies, one syntax fixture and 55 distinct
inline programs). This count measures compiled bodies in the corpus. It
does not measure runtime helper re-entry, dynamically generated source or
every possible combination of syntax. The forced-AST negative control failed
all eight bytecode witness groups as expected.
