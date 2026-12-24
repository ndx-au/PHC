# PHP-to-PHP writes over verified ingress

The [edge](edge/public/index.php) accepts a loopback GET for the count or a
POST with an `Operation-Id` header and a JSON body. It invokes the configured
read or write through its local broker. The provider adapter sends verified
PNX1 requests to the [backend](backend/public/index.php) over a Unix socket.
Both PHP servers keep network access disabled. Only the backend has file
database access. Run this example with disposable identities and data.

## Run the qualification

For OpenBSD 8.0 amd64, follow the [native qualification commands](../../scripts/ndx-qualification.md#openbsd-80-amd64).
On Linux use a user systemd instance with cgroup v2 memory delegation,
Python 3.11 or newer, the pinned Rust toolchain, Go 1.27 and a clean checkout
of the adapter at `75d1d3aeb3404dee1377c39d3d693fd1b57afc21`.
Set `SOURCE` to that checkout, `BIN` to a disposable output directory,
and `TMPDIR` to a short private absolute path for the Unix sockets.
Set `CARGO_TARGET_DIR`, `GOCACHE` and `GOMODCACHE` to your build directories.
Run these commands at the PHC repository root.

```sh
export CARGO_BUILD_JOBS=2 CGO_ENABLED=0 GOFLAGS=-p=1
export TMP="$TMPDIR" TEMP="$TMPDIR" PYTHONDONTWRITEBYTECODE=1
cargo build --locked -p phc-cli --features ndx-ingress
cmp crates/phc-ext/src/ndx/fixtures/frames.json "$SOURCE/ingress/phc/testdata/frames.json"
run_with_memory_controller() {
  systemd-run --user --quiet --wait --pipe --collect --property=Delegate=memory \
    --working-directory="$PWD" --setenv=PATH --setenv=TMPDIR --setenv=TMP \
    --setenv=TEMP --setenv=GOCACHE --setenv=GOMODCACHE --setenv=GOFLAGS \
    --setenv=CGO_ENABLED --setenv=PYTHONDONTWRITEBYTECODE python3 -u "$@"
}
run_with_memory_controller scripts/test-ndx-ingress.py "$CARGO_TARGET_DIR/debug/phc"
run_with_memory_controller scripts/test-ndx-php.py "$CARGO_TARGET_DIR/debug/phc" "$SOURCE" "$BIN"
```

The first driver checks the PHP API and listener controls. The second builds
the pinned daemons and an enrollment helper, then generates temporary edge,
backend and adapter configurations. It starts two independently enrolled
edge clients, one provider, and a local directory for Mode 1. Each PHP server
uses four workers. The driver checks worker placement and TCP listeners through
`/proc` on Linux and `ps`, process groups and `fstat` on OpenBSD. Its loopback services share a test UID. In production isolate the
adapter secrets from PHP and restrict write access to the socket directory.

## Reconciliation and fault controls

Initialize [the schema](backend/schema.sql) in `backend/state.sqlite` outside
the public directory. The qualification driver does this in each scratch copy.
The transaction takes the SQLite writer lock before looking up the key.
The key includes network, device, service, action and operation ID. Incarnation,
capability and grant are audit data. A SHA-256 digest covers length-delimited
method, path and exact body bytes. The stored result and mutation commit
together. An identical retry returns the stored result. Reusing the key with
different bytes returns 409. A database failure returns 503. Reconcile
uncertain outcomes with the same operation ID and exact original request.

The driver adds fault injection only to temporary PHP copies. It checks
four concurrent duplicates, a second caller using the same ID, precommit
exit, broker death after an observed commit, retry and backend restart.
A deliberately broken copy skips lookup and replaces ledger rows. The same
assertion must detect four effects despite only one new ledger entry.

During a held write a separate SQLite writer must encounter `SQLITE_BUSY`.
The driver then withdraws the first caller's write grant. Mode 0 restarts
the daemons with a replacement signed bundle. Mode 1 publishes a new signed
generation on the live directory stream. The writer lock must become available
before the held request could complete, with no new effect. Retrying a
committed ID must return `DENIED` while the same caller's read and the
second caller's write still succeed.
