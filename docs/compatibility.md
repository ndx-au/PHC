# Compatibility contract

The reference lane uses PHP 8.4. Passing the checked-in fixtures establishes behavior
for those cases only. PHC executes a PHP subset and does not provide the Zend ABI.

See the [extension matrix](compatibility/extension-matrix.md) for registered functions, optional features and unsupported operations.

| Area | Implemented and tested | Limits |
|---|---|---|
| Values and operators | CoW arrays with internal cursors, ordered strict comparison, integer-string comparisons, concatenation precedence | Floating point and coercion edge cases need more differential coverage |
| References | Shared cells for variables, array slots and properties; user by-reference parameters, exception mutation, named/unpacked and variadic calls, foreach aliases | Recursive array references are rejected; foreach snapshots keys; reference iteration over SPL storage/generators, native array transforms and alias edge cases remain incomplete |
| Types and properties | Return contracts, typed property aliases, declaring-class private slots, scoped/public property enumeration, readonly initialization/reassignment/unset | Broader ReflectionProperty, __sleep, legacy serialized caches, complex inheritance and multiple typed aliases need more differential coverage; class-constant declaration enforcement and dynamic metadata remain partial |
| Execution | AST cache, bounded parser, functions/classes, exceptions, autoloading and sandboxed eval | No Zend extensions, bytecode engine or tracing GC; objects live to request end |
| Native calls | Registered Rust standard-library subset | Native named signatures, complex interface enumeration order and functions reported by `phc check` remain partial |
| Callback references | Independent object-handle captures for `&$this`; `call_user_func_array` preserves array reference slots for positional/named callbacks, exceptions and native writeback | Broad PHP callback diagnostic parity and all native signatures remain incomplete |
| cURL compatibility | HTTP/HTTPS through ureq and rustls; `curl_version` exposes SSL capability and supported protocols | No libcurl is linked: version is `phc-ureq`, version_number is zero. The API/options subset is not full libcurl parity; sandbox network policy still applies |
| GD | Truecolor allocation, flood fill, filled rectangles, resampling and PNG output | GD2 encoding is unavailable. Drupal versions that probe for `imagegd2` may disable the toolkit. |
| XML capabilities | DOM, SimpleXML and XMLParser/SAX (`xml_parser_create`, handlers, `xml_parse`, `xml_parse_into_struct`) | SAX uses bounded quick-xml parsing; external entities and oversized/deep input are rejected even when `XML_OPTION_PARSE_HUGE` is set; not full libxml/expat parity |
| File creation mask | `umask()` reads/updates a request-local mask applied to ordinary file and directory creation; existing permissions are preserved | The host OS mask remains an additional constraint; a PHP request cannot relax it or change another request's mask. Explicit private temporary files retain their private creation policy |
| Regex conditionals | PCRE assertion conditionals translate to fancy-regex conditions, including nested lookahead/lookbehind and character classes | Full PCRE parity remains outside scope; named subroutines and backtracking retain their existing bounds |
| PDO | SQLite and PostgreSQL, SQLite PHP scalar functions/collations and driver subclasses, pooled PostgreSQL reset, TLS CA/hostname verification | Same-connection SQLite queries inside a PHP SQL callback raise PDOException; other connections work. Server file SQLite requires explicit trusted-app opt-in; no general VFS sandbox |
| Date/time identifiers | DateTimeZone static and procedural enumeration, region/country filtering, pinned IANA 2025b identifiers | Backward-compatible alias enumeration exposes bundled tz-rs identifiers and may differ from host-PHP packaging; native reflection signatures remain partial |
| Sessions | Private storage, atomic persistence, cross-process PHC locks, locked GC, custom save handlers and live session INI settings | PHC/PHP-FPM concurrent sharing unsupported; stable lockfiles need offline maintenance |
| Compiled preload | Fresh isolate and ordered execution per request | Immutable code changes require explicit reload or restart |

Default parser limits are 16 MiB source, 1,048,576 tokens, nesting 256 and expression chains
128, with a thirty-second parse budget and a 1 MiB stack-growth guard. The script cache evicts least recently used entries at
4,096 scripts or 64 MiB estimated charge. By default each checked lookup opens the file through
the sandbox and validates modification time and size. Unix builds also check
device, inode and change time. Deploy by atomic replacement on filesystems
where timestamp precision could hide rapid same-size edits.
These intentional limits may reject programs accepted by PHP. Test the actual app
with both runtimes before deployment.

Verified development/deployment target: Linux x86_64, Rust 1.89.0 (minimum),
installed stable, and explicit hosted compiler lanes, PHP 8.4.27 reference,
PostgreSQL 17 disposable integration. Other targets are unverified; there is no
cross-platform support commitment for this experimental release.

Static Zend-surface gaps from `phc check` on dogfood fixtures are classified in
[zend-surface-backlog.md](compatibility/zend-surface-backlog.md).

Application browser acceptance evidence (public-safe JSON) lives under
`docs/compatibility/`. Current checked-in lanes:

| App | Evidence |
|---|---|
| WordPress MariaDB/MySQL × PHC/php-reference | [wordpress-acceptance-2026-11-18.json](compatibility/wordpress-acceptance-2026-11-18.json) (4×10 checks) |
| Drupal SQLite/pgsql × PHC | [drupal-sqlite-phc-2026-11-18.json](compatibility/drupal-sqlite-phc-2026-11-18.json), [drupal-pgsql-phc-2026-11-18.json](compatibility/drupal-pgsql-phc-2026-11-18.json) (9 checks each, including validation/CSRF/restart/logout) |
| Drupal SQLite/pgsql × php-reference | [drupal-sqlite-php-reference-2026-11-16.json](compatibility/drupal-sqlite-php-reference-2026-11-16.json), [drupal-pgsql-php-reference-2026-11-16.json](compatibility/drupal-pgsql-php-reference-2026-11-16.json) |

Re-run the acceptance scripts after runtime changes before treating those files
as current. Hosted Actions execution of `application-acceptance.yml` is a
separate gate from the workflow definition.
