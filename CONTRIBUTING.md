# Contributing

Install Rust through rustup (the repository pins 1.89.0), PHP 8.4 with PDO SQLite and
PostgreSQL, and Docker plus OpenSSL for disposable database tests.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo test -p phc-cli --test cli -- --include-ignored
scripts/test-postgres.sh
scripts/test-mysql.sh
PHC_TEST_MYSQL_IMAGE=mysql:8.4 scripts/test-mysql.sh
python3 scripts/verify-reference.py
cargo build --release -p phc-cli --locked
```

Default tests visibly ignore live-reference and database tests. Explicit ignored runs
require their prerequisites and fail when missing. The database script provisions its
own loopback-only PostgreSQL/TLS fixtures, uses generated credentials, and removes its
container. Never run destructive SQL against a production DSN. Compatibility fixtures
use `.expected`, optional `.exit`, `.requires`, and reference-only normalized `.stderr` sidecars; generate new oracles using
`phc compat-test --help` and PHP 8.4, then review outputs and exit status. Existing
oracles must not be overwritten merely to make a failing interpreter test pass.
`phc check` is a static inventory, not a certification of semantic compatibility.

Ordinary CI runs the mysqli driver and PHP oracle against disposable MariaDB 11.4
and MySQL 8.4 in separate jobs. `scripts/test-mysql.sh` requires PHP 8.4 with
mysqli, Docker and OpenSSL; missing prerequisites fail the lane. Its generated
credentials and database are independent of the application fixtures. Concurrent
upload persistence and staging cleanup run in both server modes as part of the
server end-to-end suite. See [ROADMAP.md](ROADMAP.md) and
[docs/release-checklist.md](docs/release-checklist.md) for broader acceptance
and release-assurance gates.

Keep changes focused and add meaningful regressions for runtime behavior.
Avoid private hosts, personal paths, real credentials, application data, and
session IDs in published fixtures.

Dependencies must pass `cargo audit` and `cargo deny check` with the checked-in source
and license policy. Review transitive licenses when updating the lockfile. Workspace
source is dual MIT/Apache-2.0; retain dependency notices when distributing binaries.

Use signed commits where configured. Contributors should use their own identity.
