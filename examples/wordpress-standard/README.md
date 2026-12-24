# Stock WordPress compatibility fixture

## Automated independent acceptance

The tracked browser/API runner creates a new `scratch/wordpress-acceptance-*`
tree and labelled database for every invocation. It does not reuse or reset the
retained standard fixtures described below. Install the separate browser tooling:

```sh
mkdir -p scratch
python3 -m venv scratch/acceptance-tools
scratch/acceptance-tools/bin/pip install -r scripts/requirements-acceptance.txt
scratch/acceptance-tools/bin/python -m playwright install --with-deps chromium
cargo build --release -p phc-cli --locked
scratch/acceptance-tools/bin/python scripts/accept-wordpress.py
scratch/acceptance-tools/bin/python scripts/accept-wordpress.py --engine mysql
scratch/acceptance-tools/bin/python scripts/accept-wordpress.py --reference
scratch/acceptance-tools/bin/python scripts/accept-wordpress.py --engine mysql --reference
```

Each run drives the fresh web installer, browser login, invalid REST nonce
rejection, REST publishing, first/concurrent PNG uploads with byte retrieval,
an actual block-editor save, a browser media upload, pretty permalinks, server
restart with content/media/session persistence, and logout/unauthorised denial.
API and browser assertions are labelled separately in public-safe JSON on stdout;
`--output PATH` writes the same result to a new file and refuses overwrites.
Missing prerequisites and unexpected
responses fail the command; assertions are never retried. Repeat the command with
separate output filenames for bounded fresh-install campaigns, retaining every
failure rather than accepting a later success.

The runner removes its database/container/volume and application tree on success
or failure. `--keep-failed` retains private diagnostics under the ignored mode-0700
fixture, while still removing the database resources. Do not publish that tree,
browser HTML, cookies or raw logs. SIGINT/SIGTERM trigger owned-resource cleanup;
an uncatchable process/runner kill still needs an ownership-checked cleanup.
The weekly/manual `Application acceptance` workflow runs each engine/runtime in a
separate job and uploads only the public JSON result. Hosted execution evidence
must be checked independently of the workflow definition.

## Retained interactive fixtures

Pinned WordPress 7.1.3 with its bundled Twenty Twenty-Five default theme. The
[fixture manifest](fixture.json) pins the official archive SHA-256; acquisition
also verifies every file against the official WordPress checksum API. Extracted
core/theme files remain unchanged beneath ignored `scratch/`.

```sh
scripts/wordpress-standard.sh                         # PHC / MariaDB
scripts/wordpress-standard.sh --reference             # PHP reference / separate MariaDB
scripts/wordpress-standard.sh --engine mysql          # PHC / fresh MySQL
scripts/wordpress-standard.sh --engine mysql --reference
```

Docker and Python 3 are required. The selected database image is resolved once to
an immutable digest and recorded in the private `.fixture.json`. Generated
credentials and salts are written once with mode 0600; subsequent calls reuse the
same installation. An optional `--archive PATH` reuses a local archive after
checking the pinned SHA-256. The script creates a dedicated database/user, container
and volume; it does not create WordPress application tables or install a site.

Use `--teardown` with the same engine/reference selection to remove only resources
carrying the fixture's ownership label. This destroys that disposable database.
`--reset` removes owned database resources and archives the previous owned app tree
before creating a fresh fixture. Unknown trees and resources owned by another
fixture are rejected. A failed/incomplete bootstrap requires explicit reset.

The PHC template listens on `127.0.0.1:8093` (MariaDB) / `:8095` (MySQL) so it
does not collide with the Drupal SQLite (`8088`) or PostgreSQL (`8089`) fixtures.
It uses loopback, isolates, two dedicated 16 MiB PHP stacks and an
explicit 256 MiB host/PHP memory budget. Its network opt-in is a trusted-fixture
exception for the real database connection. It grants broad egress; production
sandbox defaults remain unchanged. Environment access stays empty. Automatic
updates, external HTTP and cron spawning are disabled through normal WordPress
configuration. Authentication, nonces, REST and the bundled editor remain enabled.

A native PHP reference server must use a separate fixture/database, a verified free
loopback port, and `-d sendmail_path=/bin/false` to suppress fixture mail. Its database
must never be copied into PHC. Record the actual listener because nominal 8090 may
already be occupied. No bootstrap or teardown command touches the Drupal fixture.

Handover 009 records a successful separate native-PHP browser/restart reference
baseline; its browser helpers remain local prototypes. The initial mysqli implementation has a disposable database regression runner:

```sh
scripts/test-mysql.sh
PHC_TEST_MYSQL_IMAGE=mysql:8.4 scripts/test-mysql.sh
```

The driver runner creates and removes its own database container; it does not
reuse application fixture data. The automated runner above adds browser
editor/media interaction and explicit API assertions; see
[docs/compatibility/](../../docs/compatibility/) and
[docs/release-checklist.md](../../docs/release-checklist.md) for current
results and remaining release-assurance gates. Static findings remain an
inventory rather than semantic acceptance.
