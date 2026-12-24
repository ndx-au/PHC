<!-- ndx-ste-mode: description -->
# 5. Tuning and Troubleshooting

This chapter explains how PHC manages memory, executes hot code, runs `.phpt` conformance tests, and recycles workers.

## Request-Local Cycle Garbage Collection

PHC includes a request-local cycle-collecting garbage collector covering VM frames, arrays, closures, reference cells, and weak references.
It implements PHP 8.4 destructor timing with resurrection rechecks, so cyclic object graphs are reclaimed during a request instead of waiting for isolate drop.

PHP scripts can inspect and control the collector with standard functions:

- `gc_enable()` and `gc_disable()`: Enable or disable automatic cycle collection.
- `gc_enabled()`: Return `true` when automatic cycle collection is enabled.
- `gc_collect_cycles()`: Trigger an immediate collection pass and return the number of reclaimed roots.
- `gc_status()`: Return an array with `runs`, `collected`, `threshold`, and `roots`.

## Incremental Memory Metering and `memory_limit`

PHC tracks isolate memory usage with incremental allocation accounting and paced heap sweeps.
Every native extension buffer (including XML, XPath, XSLT, and Markdown payloads) reserves bytes against the isolate budget before allocation.

Configure the per-request ceiling in `phc.toml` under `[limits]`:

```toml
[limits]
memory_mb = 128
max_ticks = 200000000
max_call_depth = 8192
```

On the CLI, pass `--memory-mb <MiB>` to `phc run` or `-d memory_limit=256M` to `phc`.
When a live object graph exceeds `memory_limit`, PHC aborts the request cleanly without panicking the server process.

## Safe-Rust Bytecode VM

PHC compiles scripts into verified bytecode. Every request starts in a fresh isolate.
The default `[code]` policy uses `validation = "checked"` and validates sources on each load.
Set `revalidate_ms` to allow bounded staleness. This overrides `server.script_revalidate_ms`.

## Preloading and reload

List individual files in `[code] preload` in execution order. PHC compiles them at startup
and runs their top-level code once per request before the main script. Globals, static
properties, objects and handles belong to that request. Use `require_once` for shared dependencies.

With `validation = "immutable"`, PHC scans the sandbox roots for regular PHP files
(`.php`) at boot. Explicit preloads can use other extensions. Keep writable trees outside
the application roots and deploy regular files without symlinks. PHP routing and includes
use the frozen file list. Ordinary filesystem operations still use the request sandbox.
To publish edits, restart the server or call `Engine::reload_generation()` in an embedding
application. Failed verification preserves the previous generation. Requests already
routed finish on the generation they selected. Supervised slots receive a copy of the
verified sources on startup and switch processes when their next job changes generation.

When a PHP thread queue fills, PHC returns HTTP `503`.
Engine panics are contained to the failing request and return HTTP `500`.

<!-- ndx-ste-mode: procedure -->
## Run `.phpt` Conformance Tests

Use `phc compat-test --phpt` to run upstream PHP `.phpt` test suites and compare results against a baseline manifest:

```bash
phc compat-test tests/phpt --phpt
```

Emit a machine-readable JSON report and enforce a baseline ratchet:

```bash
phc compat-test tests/phpt --phpt --json --baseline tests/phpt/baseline.json
```

Inspect per-request heap usage on the CLI with `--heap-report`:

```bash
phc run --heap-report script.php
```
