<!-- ndx-ste-mode: procedure -->
# 1. Quickstart

This chapter shows how to build `phc`, run PHP scripts from the command line, and serve a local web application.

## Prerequisites

Make sure that Rust 1.89 or newer is installed on your machine.
The file `rust-toolchain.toml` pins the minimum tested Rust toolchain.

## Build `phc`

Choose the build command that matches the features that you need:

- Build the default binary:

```bash
cargo build --release -p phc-cli
```

Default builds include both `xsl3` (XSLT 3.0) and `markdown-xml` (CommonMark XML 1.0).

- Build a minimal binary without `xsl3` or `markdown-xml`:

```bash
cargo build --release -p phc-cli --no-default-features
```

- Build with only one of the two features:

```bash
cargo build --release -p phc-cli --no-default-features --features xsl3
cargo build --release -p phc-cli --no-default-features --features markdown-xml
```

The release binary is written to `target/release/phc`.

## Run PHP Scripts from the CLI

`phc` accepts both `phc run` and standard `php`-compatible CLI flags.

- Evaluate inline PHP code:

```bash
phc -r 'echo PHP_SAPI, "\n";'
```

- Run a PHP script file:

```bash
phc -f script.php -- arg1 arg2
phc run script.php arg1 arg2
```

- Lint a PHP file for syntax errors without execution:

```bash
phc -l script.php
```

- List loaded extensions:

```bash
phc -m
```

- Print the runtime version:

```bash
phc -v
```

- Print loaded INI file paths:

```bash
phc --ini
```

- Override an INI value for one invocation:

```bash
phc -d memory_limit=256M -r 'echo ini_get("memory_limit"), "\n";'
```

- Start a local development server with the `php -S` flag:

```bash
phc -S 127.0.0.1:8080 -t public
```

<!-- ndx-ste-mode: description -->
Note: CLI invocations report `PHP_SAPI` as `cli`. HTTP and FastCGI requests report `PHP_SAPI` as `phc`.

<!-- ndx-ste-mode: procedure -->
## Serve a Local Application with `phc serve`

`phc serve` starts the built-in Hyper HTTP server.
If a `phc.toml` file exists in the target directory, `phc serve` loads that file.

- Serve the current directory on `127.0.0.1:8080`:

```bash
phc serve . --listen 127.0.0.1:8080
```

- Serve an application with an explicit configuration file:

```bash
phc serve phc.toml --listen 127.0.0.1:8080
```

- Override the front controller or worker count from the command line:

```bash
phc serve public --front index.php --workers 4
```

- Query the built-in health endpoint to make sure that the server responds:

```bash
curl -s http://127.0.0.1:8080/_phc/health
```
