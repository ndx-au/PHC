# P15 — One update rule for PHP increment and decrement

## Decision

Compute the next value with `RequestIsolate::increment_value` for both AST lvalues and verified local bytecode. The caller owns the write and the expression result. Prefix returns the new value, postfix returns the old value, and a discarded expression only updates the target. A diagnostic can invoke a PHP callback, so the VM roots the frame during that callback and commits a mutation only after successful evaluation.

## Reason

At 216402c, the bytecode handler converted string operands to integers. Incrementing Az produced integer 1, while the AST produced Ba. A partial numeric conversion also lost fractions. The shared rule uses the whole numeric string, preserves PHP's integer overflow promotion, handles alphanumeric carry and reports PHP 8.4 warnings and deprecations.

## Eligibility

A simple positional function call can use a verified chunk when its parameter count matches, the parameters are untyped by value without defaults or variadics, the function has no return type or reference return and all statements compile. Typed returns, reference parameters and unsupported expressions take the AST path. Loops in an AST function can still compile separately. A referenced local makes the statement dispatcher defer to the AST so the reference remains live.

Keep integer operations on the shared checked arithmetic path. Before adding a fast path, compare the actual dispatch counts as well as diagnostics, returned values and final operands against the PHP 8.4 reference.

## Verification

Build with `cargo build --locked -p phc-cli`. Run `python3 scripts/verify-operators.py` with PHP 8.4 available. The matrix compares CLI output including handler severity and message, exact float bits, final operands and process status. A second execution uses `phc run --operator-report` to require exact per-path counts on stderr. Each group runs in a fresh process with one operation shape and no other increments or decrements.

- Since P31, the script runs both reference and value parameters through verified bytecode, with specialization enabled and disabled. The eligibility rules above describe the historical P15 implementation.
- Use `--values-only --phc PATH` with a build of 216402c to reproduce the old string conversions without requiring the new reporting option.
