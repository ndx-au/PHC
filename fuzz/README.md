# PHC coverage-guided security targets

Separate tooling workspace; production dependency/lint policy is unchanged. No project
unsafe Rust is added. libFuzzer/ASan and dependencies contain native/unsafe tooling.
The production dependency versions shared with this graph are locked; fuzz-only runtime
and platform helper dependencies are additional. Review/audit both graphs. The exact-version tooling-only NCSA decision is recorded in
`deny.exceptions.toml`; wildcard path dependencies and unlicensed tooling packages
remain prohibited.

The 2026-10-26 isolated run passed the parser target, then aborted during FastCGI
startup with an ASan `odr-violation` on SQLite `aiOff` (both registrations at one
address — the shape of linker identical-constant folding, not two mapped copies).
On 2026-11-15, with `libsqlite3-sys` 0.39.1 and `nightly-2026-10-24`,
`PHC_FUZZ_SECONDS=5 scripts/fuzz-security.sh` completed all four targets
(`php_parser`, `fastcgi_params`, `native_inputs`, `array_walk_refs`) with no
ASan report. ODR detection stays enabled. Transport sequencing
(`fastcgi_transport`) and multipart body parsing (`multipart_body`) were added
later; HTTP/2 framing remains an explicit remaining R06 target. Short runs are
not a sustained campaign, coverage baseline, or release gate. The
scheduled/manual workflow remains separate from ordinary PR CI.
See [docs/release-checklist.md](../docs/release-checklist.md) for the
retained release gates.

Requires cargo-fuzz 0.13.1 and nightly-2026-10-24. Install with:

```sh
rustup toolchain install nightly-2026-10-24 --profile minimal
cargo +stable install cargo-fuzz --version 0.13.1 --locked
PHC_FUZZ_SECONDS=60 scripts/fuzz-security.sh
```

The runner limits each target's duration, per-input timeout, input length and reported
RSS, and supplies an outer process timeout. These controls do not replace an OS memory
limit on a long campaign. Use disposable runners without secrets or production network.
It fails on crashes or unexpected lockfile changes. Weekly/manual CI uploads corpus and
failure inputs for 30 days; review synthetic failure inputs before publishing them.

Targets:

- `php_parser`: parses arbitrary UTF-8 on a dedicated 16 MiB stack; never executes it.
- `fastcgi_params`: decodes malformed length/name/value bytes, and checks canonical
  encode/decode stability for accepted streams.
- `fastcgi_transport`: walks FastCGI record framing and request sequencing via
  `inspect_record_stream` without allocating ingress or executing PHP. Rejects the
  same multiplexed/out-of-order cases as the live responder.
- `native_inputs`: sends hex-encoded data to a fixed PHP adapter for XML, YAML,
  deserialization with classes denied, gzip, or image decoding, on a dedicated 32 MiB
  stack. Never evaluates fuzz bytes as PHP. Network/environment/file databases are denied;
  request memory/tick/deadline limits are set. No user files or database are loaded.
- `multipart_body`: builds a multipart/form-data body around fuzz bytes and runs
  `parse_body` under upload limits on a temporary directory; staged temps are dropped
  with `UploadGuard`. Never evaluates fuzz bytes as PHP.
- `array_walk_refs`: a fixed structured PHP adapter accepts at most sixteen byte
  values as bounded decimal integers. A Rust oracle checks nested/recursive writes,
  an existing element alias and copy-on-write visibility. No input can supply PHP
  syntax, identifiers or statements. Runs on a dedicated 16 MiB stack with network,
  environment and file-backed databases denied.

The native adapter's 4 KiB cap and parser's 16 KiB cap bound short CI campaigns; explicit
large-payload regression tests cover separate limits. libFuzzer's `cov`/`ft` feedback
counts are not source-line coverage percentages. Short passing campaigns are not proof
of parser safety; HTTP/2 framing and longer sustained corpus review remain open under R06.

Crash replay example (use the exact recorded nightly/lockfile/source):

```sh
cargo +nightly-2026-10-24 fuzz run native_inputs fuzz/artifacts/native_inputs/CRASH_FILE
```

See the [Rust Fuzz Book](https://rust-fuzz.github.io/book/cargo-fuzz/tutorial.html) for
coverage-guided execution. Record source/lock hashes, seed, duration, target, executions,
feedback and exit status in evidence. Tests must preserve sandbox denial and dedicated
execution stacks; never make a crash disappear by granting authority or removing limits.
