# PHC — PHP Hypertext Clone

**Run existing PHP applications on a memory-safe Rust runtime.**

PHC is an experimental PHP 8 runtime and application server written in Rust. It executes PHP without the Zend Engine or the Zend C extension ABI, with request-local execution, sandboxed filesystem access, and network access disabled by default.

PHC was created following the PHP2Shell disclosures to explore a practical migration path for PHP application owners who want to reduce their exposure to native runtime memory vulnerabilities while preserving their existing application code. Workspace Rust forbids `unsafe_code`.

PHC has passed documented application acceptance workloads for stock Drupal 11 (SQLite and PostgreSQL `pg_trgm`) and stock WordPress (MariaDB 11.4 and MySQL 8.4).

**Need secure service-to-service communication?** Optional integration with [ndx-ip](https://github.com/ndx-au/ndx-ip) lets two network-disabled PHP applications communicate over hybrid post-quantum TLS 1.3 (`X25519MLKEM768` / `SecP384r1MLKEM1024`) with zero TCP listener on the backend and **no NDX Sentinel installation or subscription required**. You control the identities and infrastructure.

**v0.1.0-alpha.1 is an experimental alpha.** Use it for evaluation and compatibility testing. PHC has yet to qualify for 1.0 GA. See the [changelog](CHANGELOG.md) for changes and known limits.

[User Manual](docs/manual/README.md) · [Compatibility](docs/compatibility.md) · [Extension matrix](docs/compatibility/extension-matrix.md) · [PHP-to-PHP NDX Demo](examples/ndx-php-to-php/README.md) · [Security Model](SECURITY.md) · [Roadmap](ROADMAP.md)

---

## Standalone post-quantum service calls with `ndx-ip`

Two PHP applications can communicate securely while neither application has permission to open an ordinary network connection:

```text
                 PHP application A
                 Network disabled
                         │
                  phc_ndx_call()
                 phc_ndx_invoke()
                         │
                Local Unix socket
                         │
                     ndx-netd
                         │
             Authenticated ndx-ip overlay
             Hybrid post-quantum TLS 1.3
             Explicit service capabilities
                         │
                     ndx-netd
                         │
                Verified Unix ingress
                         │
                 PHP application B
                 Network disabled
                 No public TCP listener
                  phc_ndx_peer()
```

| Function | Developer benefit |
|---|---|
| `phc_ndx_call()` | Execute an authorised read operation over the local broker |
| `phc_ndx_invoke()` | Submit an authorised write with an operation identifier |
| `phc_ndx_peer()` | Inspect verified inbound peer identity and capability context |

See [examples/ndx-php-to-php](examples/ndx-php-to-php/README.md) and the [architectural decision record](docs/decisions/m10-ndx-ip-services.md) for the standalone PHP-to-PHP example and transactional reconciliation controls. PHC supports hybrid post-quantum-protected service communication through its optional integration with `ndx-ip`; enabling PHC does not automatically upgrade ordinary HTTPS, database connections, or application cryptography.

---

## Pre-Release Readiness Matrix

PHC compiles PHP to three-address register bytecode. Workers share immutable compiled units and keep request state local. Fibers suspend VM frames and resume native callbacks without creating an OS thread per fiber.

Extension coverage is [partial](docs/compatibility/extension-matrix.md). HTTP responses are buffered, and explicit SAPI flush is unsupported. The [P34 benchmarks](docs/decisions/p34-ndx-transport-and-1-0-gate.md) show performance gaps against PHP-FPM 8.4, including JSON processing.

| Capability | Public status |
|---|---|
| PHP 8 runtime and application server | Implemented, compatibility developing |
| Request-local execution and sandboxing | Implemented (`forbid(unsafe_code)` in workspace Rust) |
| Drupal 11 on SQLite and PostgreSQL | Documented acceptance workloads passed |
| WordPress on MariaDB 11.4 and MySQL 8.4 | Documented acceptance workloads passed |
| Composer, PHPUnit, Symfony, Laravel | Scoped offline smoke-test coverage |
| Linux, OpenBSD 8.0, macOS arm64, and WSL2 | Linux cgroup v2, OpenBSD `RLIMIT_DATA`, macOS sampled RSS supervision, and WSL2 parity qualified |
| NDX outbound calls and verified ingress | Implemented and opt-in (`--features ndx,ndx-ingress`) |
| **M11** runtime and performance hardening | Completed (`53.5×` typed OOP, `58.1×` CoW array, `2,922×` DOM `loadXML`; see [P21](docs/decisions/p21-linux-qualification.md), [P22](docs/performance/p22-linux.md), [P23](docs/performance/p23-linux.md)) |
| **M12–M15** pre-1.0 architecture redesign | Implemented with 16-byte values and strings, 56-byte objects, a unified VM and a 4 MiB default PHP stack |
| **R06** protocol coverage and sustained fuzzing | Open |
| **R08** hosted provenance and independent rebuild | Open |
| **R09** repository administration qualification | Open |
| **R13** native resource assurance | Open |
| Production release | Pending qualification |

Tracked acceptance runners create independent fixtures and public-safe JSON under [`docs/compatibility/`](docs/compatibility/):

| App | Runner | Matrix |
|---|---|---|
| WordPress | [examples/wordpress-standard](examples/wordpress-standard/README.md) | MariaDB/MySQL × PHC/php-reference |
| Drupal | [examples/drupal-standard](examples/drupal-standard/README.md) | SQLite/pgsql × PHC/php-reference |

See the [release checklist](docs/release-checklist.md) and [remediation record](docs/security/remediation.md). Framework core and `vendor/` trees are not published here.

---

## Crates

| Crate | Role |
|-------|------|
| `phc-value` | `PhpValue`, copy-on-write `PhpArray`, binary-safe strings |
| `phc-syntax` | PHP 8 lexer (HTML / `<?php` / `<?=`) and parser |
| `phc-vm` | Per-request isolate, register VM and immutable `CompiledUnit` repository, cycle-collecting GC, incremental memory metering, OOP |
| `phc-ext` | Native stdlib: strings, arrays, PCRE, JSON, `pack`/`unpack`, OpenSSL, date, fs, `finfo`, cURL (`curl_multi_*`), GD (incl. WebP/alpha/rotate), DOM/SimpleXML/XPath 3.1 (`xee-xpath`/`xot`), PDO, `mysqli`, sessions, plus default-on `xsl3` (XSLT 3.0) and `markdown-xml` (CommonMark XML 1.0) |
| `phc-server` | HTTP (Hyper) and optional FastCGI, upload guards, worker pool, Linux/OpenBSD/macOS/WSL2 supervision |
| `phc-cli` | `phc` binary |

## Build

Requires Rust 1.89+ (edition 2024). `rust-toolchain.toml` pins the minimum tested toolchain.

```bash
cargo build --release -p phc-cli
# Optional NDX standalone service integration:
# cargo build --release -p phc-cli --features ndx-ingress
# Default build includes xsl3 and markdown-xml. To opt out for a smaller binary:
# cargo build --release -p phc-cli --no-default-features
# binary: target/release/phc
```

```bash
cargo test --workspace --locked
```

Database differential tests are ignored by default and fail closed when prerequisites are missing. Disposable helpers provision and tear down their own loopback containers:

```bash
scripts/test-postgres.sh          # PostgreSQL + TLS + zero-skip compat/reference
scripts/test-mysql.sh             # MariaDB 11.4 mysqli lane
PHC_TEST_MYSQL_IMAGE=mysql:8.4 scripts/test-mysql.sh
```

Full contributor gates are in [CONTRIBUTING.md](CONTRIBUTING.md).

## CLI

```bash
phc -r 'echo PHP_SAPI, "\n";'        # php-compatible CLI flags (-r, -f, -d, -l, -m, -v, --ini, -S)
phc run script.php [args...]
phc serve .                          # document root, or ./phc.toml
phc check --config phc.toml
phc serve phc.toml --listen 127.0.0.1:8080
phc check src --exclude vendor
phc compat-test tests/compat         # diff *.php against sibling *.expected
phc compat-test tests/phpt --phpt    # run upstream .phpt conformance tests
```

`phc run` reports `PHP_SAPI` as `cli`. HTTP/FastCGI requests report `phc`.

`phc check` is a static inventory, not a semantic compatibility certificate. It parses every `.php` / `.phtml` under a tree and lists called functions and referenced classes that PHC does not implement.

## Serve

`phc serve` looks for `phc.toml` in the given directory (or loads that file if you pass it). Relative paths in the file are resolved against the directory that contains it.

```toml
[http]
listen = "127.0.0.1:8080"
document_root = "public"
front_controller = "index.php"

max_in_flight = "auto"
max_connections = "auto"
[runtime]
backend = "threads"
workers = 8
queue = "auto"
[code]
validation = "checked"
preload = []

[limits]
request_timeout_secs = 30
request_memory_mb = 128
max_ticks = 200000000
max_call_depth = 8192

[sandbox]
# Empty allowed_roots means the document root's parent.
allow_network = false
# Host env vars visible to getenv(); default is deny-all.
# env_allowlist = ["APP_*", "PATH"]

[php.session]
name = "PHPSESSID"
cookie_httponly = true
cookie_samesite = "Lax"

[php.ini]
display_errors = "0"
```

Defaults that matter for production:

- Network is off until `sandbox.allow_network = true` (PDO PostgreSQL, curl, `fsockopen`, URL wrappers).
- Host environment is not visible to `getenv()` unless you set `env_allowlist`.
- Uploads, `.env`, `.git`, and PHP source are never served as static files.
- `X-Forwarded-For` / `X-Forwarded-Proto` are honoured only from `trusted_proxies` (loopback by default).
- A full PHP thread queue returns **503**. Engine panics are contained to that request (**500**).
- `GET /_phc/health` is public JSON. `GET /_phc/metrics` is Prometheus text, restricted to `ops_allow`.

See the [User Manual](docs/manual/README.md), [compatibility](docs/compatibility.md), [operations](docs/operations.md), [security policy](SECURITY.md), and [contributing](CONTRIBUTING.md). Memory budgets and cancellation are cooperative; use OS isolation for hard resource limits. Server file-backed SQLite requires explicit `sandbox.allow_file_databases = true` for trusted applications.

## License

[MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE)
