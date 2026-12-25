<!-- ndx-ste-mode: description -->
# 2. Running Existing PHP Apps

PHC targets self-contained PHP 8 applications and standard PHP developer tools.
This chapter explains how to inspect an existing codebase, configure INI values, run common frameworks, and account for differences from Zend PHP.

<!-- ndx-ste-mode: procedure -->
## Pre-Flight a Codebase with `phc check`

Run `phc check` before you deploy an existing PHP application.
The command parses every `.php` and `.phtml` file under a directory and lists syntax errors, unsupported functions, and unsupported classes.

```bash
phc check src --exclude vendor
```

Add `--json` to emit machine-readable output for CI pipelines:

```bash
phc check src --exclude vendor --json
```

<!-- ndx-ste-mode: description -->
Note: `phc check` performs a static inventory. It does not guarantee runtime semantic parity.

<!-- ndx-ste-mode: procedure -->
## Load `php.ini` and `-d` Overrides

PHC reads standard `php.ini` files and supports `-c`, `-n`, and `-d` flags on the CLI.

- Load a specific `php.ini` file:

```bash
phc -c /path/to/php.ini script.php
```

- Ignore all `php.ini` files:

```bash
phc -n script.php
```

- Override INI directives from the command line:

```bash
phc -d display_errors=1 -d date.timezone=UTC script.php
```

In server mode, set INI directives under the `[php.ini]` table in `phc.toml`.

<!-- ndx-ste-mode: description -->
## Supported Applications and Frameworks

WordPress and Drupal have application acceptance suites. The four offline framework simulations use local PHP implementations. The [locked Symfony profile](../../tests/frameworks/README.md) separately tests real Routing and HttpFoundation packages over HTTP with SQLite.

- **WordPress**: Stock WordPress passes installer, authentication, content, media, and persistence lanes on MariaDB 11.4 and MySQL 8.4. See [examples/wordpress-standard](../../examples/wordpress-standard/README.md).
- **Drupal 11**: Stock Drupal 11 passes installer, authentication, content, media, and persistence lanes on SQLite and PostgreSQL 16 (`pg_trgm`). See [examples/drupal-standard](../../examples/drupal-standard/README.md).
- **Composer**: Offline smoke tests cover autoload generation and package metadata handling.
- **PHPUnit**: Offline smoke tests cover test discovery, assertions, and exception expectations.
- **Symfony**: Offline smoke tests cover routing, HTTP foundation objects, and dependency injection patterns.
- **Laravel**: Offline smoke tests cover container bindings, routing, and request/response lifecycles.

## Honest Differences from Zend PHP

PHC is not a drop-in replacement for every Zend Engine feature or PECL extension.
Review these architectural differences before migration:

- **No Zend C API or PECL ABI**: Binary `.so` extensions compiled for Zend PHP do not load in PHC. All built-in extensions are written in safe Rust.
- **Deny-by-default server sandbox**: Outbound network calls, host environment variables, file-backed SQLite databases, and subprocess execution (`proc_open`/`popen`) are disabled in server mode until an operator enables them.
- **Dedicated interpreter threads**: PHP executes on dedicated OS threads (`php_stack_mb`), never on Tokio async worker stacks.
- **FastCGI routing**: PHC ignores `SCRIPT_FILENAME` from upstream proxies and routes every request through `document_root`.
- **Optional Cargo features**: XSLT 3.0 (`xsl3`) and CommonMark XML 1.0 (`markdown-xml`) are enabled by default and can be excluded at build time with `--no-default-features`.
