# P22 Linux qualification

Revision `3a8c11a` improves the array, string and XML workloads. **Qualification remains open.** The C1 FastCGI median improved by 1.38× against a 3× goal. The A3 difference was small relative to sample variation. Both PHC binaries stopped at the unsupported GD function `imagecolorallocate()` in the full D3 script.

## Measurements

All times are medians in milliseconds. The comparison uses the supplied Linux glibc release executable (SHA-256 prefix `f5cbbb400563720d`), the candidate built with `cargo build --release -p phc-cli --locked` and PHP 8.4.29. The host ran Linux x86-64 on a shared Xeon E5-2690 v4 with eight available CPUs. Rust 1.89.0 used two build jobs. Concurrent compilation and other host activity affected the measurements. Historical VM timings were excluded from the ratios.

| Workload | Baseline | Candidate | PHP | Speedup |
|---|---:|---:|---:|---:|
| A2, 5,000 entries | 820.431 | 17.693 | 1.781 | 46.37× |
| A3, 4,000 pairs | 241.266 | 233.956 | 5.857 | 1.03× |
| C1 JSON, CLI | 6.054 | 4.532 | 0.798 | 1.34× |
| C1 JSON, FastCGI p50 | 14.948 | 10.813 | 2.039 | 1.38× |
| C1 JSON, FastCGI p95 | 25.513 | 20.325 | 3.883 | 1.26× |
| D3 string construction, 1,600 appends | 309.759 | 4.736 | 0.479 | 65.40× |
| DOM construction and XML load, 256 KiB | 19,649.180 | 6.724 | 5.313 | 2,922.30× |
| XPath construction and first query | 8,992.607 | 45.290 | 1.508 | 198.56× |
| Repeat query | 8,882.518 | 3.234 | 0.922 | 2,746.48× |

CLI measurements used nine runs on one CPU with alternating engine order. A script timer covered the PHP body and buffered output, excluding process startup. A2 returned the same sum, lengths and distinct original and modified leaf values. A3 collected 15,996 entries. C1 built 250 structured items, encoded 53,741 bytes and decoded 250 items.

FastCGI used four clients and four workers with server affinity restricted to two CPUs. Each of three runs included two seconds of warmup and ten seconds of measurement. PHC used isolate mode with 4 MiB request and upload limits and a 512 MiB aggregate buffer budget. The PHP reference used FPM with OPcache. All measured requests succeeded. An initial baseline with default buffer settings returned 503 responses and was excluded. Median throughput rose from 256.51 to 341.27 requests per second.

The D3 fixture generated 223,927 bytes. Three stage measurements used whitespace padding before the closing tag to reach exactly 262,144 bytes after construction. The query selected featured items by attribute and returned 400 matches both times. The median combined load and first query fell from 28,641.787 to 52.014 ms. This measures the XML stages only. The complete script exited 255 on both PHC builds during GD work. PHP completed the GD stage.

## Controls and limitations

- A retained object graph and a growing string each failed twice with the expected 4 MiB memory fatal. A discarded 20,000-object cycle workload completed at 16 MiB in PHC and PHP. Direct native object insertion with GC disabled also tripped the quota.
- Shared array and string snapshots remained unchanged, references observed writes, and scalar and non-array object writes raised errors.
- XPath results reflected attribute edits, append and removal. Reloading the document made an existing PHC XPath object see the replacement tree as requested. PHP 8.4.29 retained the previous tree in that case.
- DOCTYPE, external entity declarations and oversized input were rejected. A scalar XPath count over 1,000 elements kept the PHP object arena below ten objects.

## Linux verification

Formatting passed. Each configuration passed locked workspace Clippy with all targets and warnings denied, locked workspace tests, the CLI build and the 15-case PHPT corpus. Eight opt-in integration tests remained ignored per lane. The release binary separately passed all 15 PHPT cases.

| Configuration | Workspace tests passed | Failed |
|---|---:|---:|
| Default | 386 | 0 |
| `ndx` | 399 | 0 |
| `ndx-ingress` | 403 | 0 |
| `--no-default-features` | 374 | 0 |
