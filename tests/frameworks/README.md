# Framework qualification

## Locked Symfony HTTP profile

Run from the repository root with PHP 8.4, PDO SQLite, Composer 2, Python 3 and a built PHC binary.

```sh
cargo build --locked -p phc-cli
python3 scripts/qualify-symfony.py --phc target/debug/phc --controls
```

Composer installs the [locked profile](symfony-profile/composer.lock) with plugins and scripts disabled. Packages come from the Composer cache or the network. For offline repetition, warm the cache once and set `COMPOSER_DISABLE_NETWORK=1`. The report includes the lock digest, package revisions, PHC digest and runtime versions.

The profile uses `Response::send(false)` on both runtimes to compare buffered output. Streaming and explicit SAPI flushing are outside this profile. The harness uses separate temporary copies for PHP and PHC, binds to loopback and permits file databases only in the disposable PHC configuration. Two POST requests exercise Symfony Routing and HttpFoundation, write through PDO and read back the values. The harness requires matching HTTP 201 responses, decoded JSON and independent SQLite reads after each operation. The controls must detect altered stored expectations and a missing installed checkout on each runtime. Missing prerequisites fail the command.

This profile covers those components and routes only. A Symfony full-stack kernel, other frameworks and production capacity require separate evidence.

## Offline simulations

This directory contains self-contained, disposable offline PHP smoke suites exercising core runtime patterns from major PHP ecosystems under `phc`:

1. **`composer/smoke.php`** — `dump-autoload` style PSR-4 and classmap autoloader generation and class resolution via `spl_autoload_register`.
2. **`phpunit/smoke.php`** — test discovery via Reflection, assertions (`assertSame`, `assertEquals`, `assertCount`, `expectException`), data providers, and summary reporting.
3. **`symfony/smoke.php`** — HTTP `Request`/`Response`, `Router`, `Container` (DI), and `EventDispatcher` patterns.
4. **`laravel/smoke.php`** — Reflection-based Service Container auto-wiring, `Router`/Middleware pipeline, and `Validator` rules.

## Optional Live Upstream Checkout Hooks

When local checkouts of upstream frameworks are available on a host, the Rust harness (`crates/phc-cli/tests/frameworks.rs`) supports optional environment-gated smoke checks:

- `PHC_LIVE_COMPOSER_DIR` — path to a local Composer checkout (runs `bin/composer --version`).
- `PHC_LIVE_PHPUNIT_DIR` — path to a local PHPUnit checkout (runs `phpunit --version`).
- `PHC_LIVE_SYMFONY_DIR` — path to a local Symfony app/checkout (runs `bin/console --version`).
- `PHC_LIVE_LARAVEL_DIR` — path to a local Laravel app/checkout (runs `artisan --version`).

Run `cargo test --locked -p phc-cli --test frameworks live_framework_checkouts -- --ignored --nocapture` to exercise configured version hooks. The explicit test reports each missing directory variable and fails if none is configured. Ordinary offline test runs report the live test as ignored.
