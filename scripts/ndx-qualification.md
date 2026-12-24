# NDX qualification

Use Python 3.11 or newer with SQLite, Go 1.27.1 and a clean Git checkout of
the broker at `75d1d3aeb3404dee1377c39d3d693fd1b57afc21` including its
history. Set `SOURCE` to that checkout, `BIN` to a disposable output directory,
`CARGO_TARGET_DIR` to the build directory and `TMPDIR` to a short, private
absolute path with room for Unix socket names. The scripts create loopback
listeners and fresh identities and remove their temporary data on exit.
Keep assertions enabled. Run from the PHC repository root.

## macOS arm64

On macOS 27.3 arm64 with Rust 1.89.0, formatting passed, and workspace
Clippy and tests passed with default features, `ndx`, `ndx-ingress` and
`--no-default-features`. The default CLI passed all 15 PHPT cases. The four
local checks below passed, including ingress on both backends and supervised
recovery with one and two workers. This run excluded the external Go broker.

For the local checks below, use Rust 1.89.0, Apple command line developer
tools and Python 3.9 or newer. They run without a broker checkout. Use a
short private temporary directory to leave room for the canonical Unix
socket name. The client and ingress resolve parent directories, including
the system aliases for `/var` and `/tmp`. Use a socket directory owned by the
service account with mode 0700. A root-owned sticky ancestor is permitted
above that directory. Socket leaves must be real Unix sockets. Tokio's
`peer_cred()` uses `LOCAL_PEEREPID` and `getpeereid` on Darwin. PHC checks
the kernel UID before sending broker data or dispatching an adapter request.

```sh
cargo build --locked -p phc-cli --features ndx-ingress
phc="${CARGO_TARGET_DIR:-target}/debug/phc"
python3 scripts/test-lifecycle.py --phc "$phc"
python3 scripts/test-server-survival.py --binary "$phc"
python3 scripts/test-supervised-worker.py --binary "$phc" --workers 2
python3 scripts/test-ndx-ingress.py "$phc"
```

The memory control holds 160 MiB for up to half a second against a 64 MiB
RSS threshold and requires a watchdog log, HTTP 500 and successful replacement.
A shorter burst can finish between samples. See the
[supervision limits](../docs/manual/03-production-and-sandbox.md#macos-arm64).
For the separate broker exercise, use the pinned checkout and Go prerequisites
above and run `python3 scripts/test-ndx-mode0.py "$phc" "$SOURCE" "$BIN"`.

## OpenBSD 8.0 amd64

Use the native Rust 1.98.1 compiler and matching Clippy package. The
supervised tests need permission to start process groups and a data limit
large enough for 256 MiB workers. The saturation test uses up to 34 workers.
Run each command directly as the test account.

```sh
export CGO_ENABLED=0 GOFLAGS=-p=1 TMP="$TMPDIR" TEMP="$TMPDIR"
cargo build --locked --features ndx-ingress
phc="$CARGO_TARGET_DIR/debug/phc"
python3 -u scripts/test-lifecycle.py --phc "$phc"
python3 -u scripts/test-server-survival.py --binary "$phc"
python3 -u scripts/test-supervised-worker.py --binary "$phc" --workers 2
python3 -u scripts/test-ndx-mode0.py "$phc" "$SOURCE" "$BIN"
python3 -u scripts/ndx_c2.py "$phc" "$SOURCE" "$BIN"
python3 -u scripts/test-ndx-online.py "$phc" "$SOURCE" "$BIN"
python3 -u scripts/test-ndx-ops.py "$phc" "$SOURCE" "$BIN"
python3 -u scripts/test-ndx-ingress.py "$phc"
python3 -u scripts/test-ndx-php.py "$phc" "$SOURCE" "$BIN"
```

The supervised fixture checks process-group placement, the inherited hard
and soft data limits, memory exhaustion, deadline and crash recovery, and
shutdown drain. It permits a subprocess only in its disposable server to
observe limits and verify descendant teardown. NDX uses Unix peer credentials
with network access disabled in PHP. The [PHP-to-PHP workload](../examples/ndx-php-to-php/README.md)
checks both modes on both backends and uses `fstat` to rule out TCP sockets
in the ingress-only PHP server and its workers.

## WSL2

Enable `systemd=true` in the `[boot]` section of `/etc/wsl.conf` and delegate
cgroup v2 memory controls for supervised tests. Use native WSL2 ext4 for
`TMPDIR`, runtime state and Unix sockets so NDX can check `SO_PEERCRED`.
Windows DrvFs under `/mnt/c` can return `EOPNOTSUPP` on `AF_UNIX` bind.

Set socket parent directories to `0700` or `0755` explicitly. To exercise
Ubuntu's default `0002` umask and verify rejection of group-writable `0775`
parents, run `(umask 0002 && cargo test --workspace --locked --features ndx-ingress)`.

## Linux and the C2 workload

Use the pinned Rust toolchain. Tests that launch supervised workers require
cgroup v2 memory delegation as shown under operational gates. The standalone
C2 and online tests also accept the earlier broker pin
`52c0239f0b8011863aadf972c33f4d77816d572e`.

```sh
export CGO_ENABLED=0 GOFLAGS=-p=1
cargo build --locked --features ndx
python3 -u scripts/ndx_c2.py "$CARGO_TARGET_DIR/debug/phc" "$SOURCE" "$BIN"
```

The Go helper uses the upstream module's existing bbolt dependency. Each write
increments a durable counter and stores the result and digest in the same
transaction. Only authenticated network, peer, service and action data from
`AcceptVerified` and the supplied operation ID form the key. The request digest
covers method, path and unmodified body bytes. A C1 query returns the counter
and number of unique keys, so the harness can detect multiple effects even
when the last result overwrites the previous record.

The runner checks concurrent and sequential retries, independent callers,
changed path and body, rollback, timeout and response loss. It restarts both
service and broker with their existing identities and reloads the ledger.
The final control disables deduplication for four concurrent calls and requires
the same single-effect assertion to fail. Keep the receiver confined to tests.

## Online directory

```sh
python3 -u scripts/test-ndx-online.py "$CARGO_TARGET_DIR/debug/phc" "$SOURCE" "$BIN"
(cd "$SOURCE" && go test -mod=readonly -count=1 -v ./overlay/transport ./broker -run 'Test(CertificateLifetime|SameAuthority|HandshakeAcrossViewUpdate|CallAcrossViewUpdate|ProtocolFixtures)$')
```

The upstream pin includes renewal commit `985d984482d511372868e6233c259f978491fac3`
and certificate commit `485291ec478c6a914c72007b4c072194cb2d78f2`.
The driver starts a real Mode 1 publisher and subscribes both provider and
callers with ephemeral mTLS credentials. It holds C1 and C2 responses across
a 30-second renewal and checks persisted generation and view sequence. A second
caller runs the archived `31830d2a8c6dd71a36ba8f0cb3e07c995ad0d195` daemon as
the negative control. Pausing just the publisher across the 60-second view
lifetime exercises expiry and recovery. A signed generation-2 withdrawal must
interrupt held responses and deny a previously committed ID. The check also
runs against usable sessions with the withdrawal withheld.

A separate Go build overlay advances the transport certificate clock by 26
hours for both peers. The driver checks active and new calls in the same
processes. The directory and host clocks stay unchanged. The upstream tests
also exercise concurrent certificate selection, SPKI continuity, failed
refresh and handshake expiry.

## Operational gates and benchmark

On Linux, run the following from the project root. Set the listed scratch, build and
cache variables in the invoking shell first. The transient user unit needs
cgroup v2 memory delegation.

```sh
systemd-run --user --quiet --wait --pipe --collect --property=Delegate=memory \
  --working-directory="$PWD" --setenv=PATH --setenv=TMPDIR --setenv=TMP \
  --setenv=TEMP --setenv=GOCACHE --setenv=GOMODCACHE --setenv=GOFLAGS \
  --setenv=CGO_ENABLED --setenv=PYTHONDONTWRITEBYTECODE=1 \
  python3 -u scripts/test-ndx-ops.py "$CARGO_TARGET_DIR/debug/phc" "$SOURCE" "$BIN"
```

The test runs both PHC backends against a Mode 0 broker. A Unix relay holds a
real identity response while the issuing daemon exits. It forwards PHC's
unchanged POST to the new daemon and checks the wire error and PHP exception.
PHC then connects directly to the replacement.

With 34 workers, the receiver holds 32 reads while two writes must return
`rate_limited` and increment the matching failure series. With four workers,
the driver disconnects four clients after all four requests reach the
receiver, then checks that the four handlers are cancelled and all four
slots accept overlapping work again. It repeats this three times, checks
worker identities, replacements and idle FD counts, and fills all 32 broker
slots again. The controls send a held request through the overflow deadline
check and occupy one worker during the capacity check.

Each benchmark uses four warm workers, one outstanding request, five warmups
and 100 measured calls per class. Each sample includes a fresh loopback HTTP
connection, PHC request handling, Unix broker identity and POST, overlay TCP
and mTLS, HTTP/2 dispatch, receiver work, the complete reply and client JSON
decoding. C2 sends `{}` with a new ID and includes a durable bbolt transaction.
A separate Go build overlay times each broker `Engine.Dial` with the monotonic
clock. Its measured duration is the fresh connection setup component of the
full latency. It excludes HTTP/2 exchange and makes no prediction about reuse.
The runner checks one successful dial per sample, reports nearest-rank
percentiles and completed calls per elapsed second, and prints raw nanoseconds.
RSS is a post-batch snapshot in KiB from Linux VmRSS or OpenBSD `ps` for PHC including workers,
the broker and the receiver. Summing worker RSS counts shared pages repeatedly.
