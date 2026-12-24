<!-- ndx-ste-mode: description -->
# PHC User Manual

PHC is a memory-safe PHP 8 runtime and application server written in Rust.
The workspace forbids `unsafe_code`, and it does not use the Zend C API or PECL binary ABI.
Scripts execute in per-request isolates with a native Rust standard library, a safe-Rust bytecode VM, and a request-local cycle garbage collector.

## Chapters

Read the manual in order, or jump to the topic that you need:

1. [Quickstart](01-quickstart.md): Build `phc` with default or optional Cargo features, run PHP scripts from the CLI, and serve a local application.
2. [Running Existing PHP Apps](02-running-apps.md): Inspect a codebase with `phc check`, load `php.ini` and `-d` overrides, run common PHP frameworks, and review differences from Zend PHP.
3. [Production Deployment and Sandbox](03-production-and-sandbox.md): Write `phc.toml`, understand the deny-by-default sandbox, connect FastCGI to nginx or Caddy, and run supervised workers on Linux, OpenBSD and macOS arm64.
4. [Built-in and Optional Extensions](04-extensions.md): Use native PDO, mysqli, OpenSSL, GD, cURL, `pack`/`unpack`, `finfo`, XML/XPath 3.1, XSLT 3.0 (`xsl3`, enabled by default), and CommonMark XML 1.0 (`markdown-xml`, enabled by default).
5. [Tuning and Troubleshooting](05-tuning-and-troubleshooting.md): Tune request-local cycle GC, memory metering, bytecode execution, `.phpt` conformance runs, and worker recycling.

## Related Documents

The repository also includes reference documents for operators and contributors:

- [Compatibility notes](../compatibility.md)
- [Operations guide](../operations.md)
- [Security policy](../../SECURITY.md)
- [Contributing guide](../../CONTRIBUTING.md)
