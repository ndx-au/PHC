# Drupal 11 standard dummy

A **gitignored** Drupal 11 `recommended-project` used to exercise PHC against a
popular PHP framework. Core and `vendor/` are not published in this repository.

## Automated independent acceptance

The tracked browser runner creates a new `scratch/drupal-acceptance-*` tree and
(for PostgreSQL) a labelled disposable database for every invocation. It does
not reuse or reset retained standard fixtures. Install the browser tooling:

```sh
mkdir -p scratch
python3 -m venv scratch/acceptance-tools
scratch/acceptance-tools/bin/pip install -r scripts/requirements-acceptance.txt
scratch/acceptance-tools/bin/python -m playwright install --with-deps chromium
cargo build --release -p phc-cli --locked
scratch/acceptance-tools/bin/python scripts/accept-drupal.py --backend sqlite
scratch/acceptance-tools/bin/python scripts/accept-drupal.py --backend pgsql
scratch/acceptance-tools/bin/python scripts/accept-drupal.py --backend sqlite --reference
scratch/acceptance-tools/bin/python scripts/accept-drupal.py --backend pgsql --reference
```

Each run drives a fresh standard-profile install, anonymous page, login, Basic
page body through the browser, required-field validation, CSRF rejection without
content side effects, Basic page create/read, content-type create/overview,
restart persistence, and logout/anonymous persistence. Results are public-safe
JSON on stdout; `--output PATH` refuses overwrites. Missing prerequisites and
unexpected responses fail immediately; assertions are never retried.

Owned database/container and application trees are removed on success or
failure (`--keep-failed` retains private diagnostics only). The weekly/manual
`Application acceptance` workflow runs each backend/runtime in a separate job
and uploads only the public JSON. Hosted execution evidence must be checked
independently of the workflow definition.

## Recreate (manual retained fixture)

From the PHC repository root (needs Composer 2.7+ and a host PHP only to
install packages):

```bash
./scripts/drupal-standard.sh
cargo build --release -p phc-cli
target/release/phc check scratch/drupal-standard/web --exclude vendor
target/release/phc serve scratch/drupal-standard/phc.toml
```

Open <http://127.0.0.1:8088>. The first visit is Drupal’s installer. Use SQLite
under `web/sites/default/files` for the first site; PostgreSQL is a second pass
with a disposable database (see `scripts/test-postgres.sh` for the pattern).

`phc check` is a gap inventory, not acceptance. Prefer the automated runner above
for evidence.

The fixture enables `allow_url_fopen` so HTTP client libraries can select PHC's
URL stream transport. Outbound requests remain blocked by `allow_network = false`;
constructing a client does not grant network access.
