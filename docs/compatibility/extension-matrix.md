# PHC extension matrix

The default registry exposes **677 global functions**. The minimal build exposes
675. Adding `ndx` to the default build gives 679 and `ndx-ingress` gives 680.
Each name counts once, including aliases. Methods, classes, interfaces, constants,
syntax and VM instructions are excluded. A zero can therefore represent a
class-only API. Counts use the PHP 8.4 extension owning the corresponding global
function. The standard row also includes PHC's `log2` and `headers_sent_info`.

**Implemented** means the narrowly described operation is provided. **Partial**
means callers must check individual functions, options and behavior. **Unsupported**
means there is no corresponding extension. No row promises Zend ABI compatibility.
The registry test checks the reported module list, one entry point per row and
the global total in each build. Drivers share the PDO entry point.

| Module | Status | Functions | Registry witness | Scope and limits |
|---|---|---:|---|---|
| Core | partial | 48 | `function_exists` | Runtime introspection, types, errors and handlers. INI behavior is selective. |
| standard | partial | 375 | `strlen` | Arrays, byte strings, formatting, math, packing, serialization, environment, filesystem, streams, HTTP headers, cookies, URLs, process and TCP APIs. Sandbox grants still apply. `flush()` commits web headers and preserves user buffers. Transport delivery waits for request completion. Header callbacks are unavailable. |
| calendar | partial | 1 | `cal_days_in_month` | Gregorian months only. |
| date | partial | 19 | `date` | DateTime classes, time zones, parsing and formatting. Incomplete relative grammar and parse diagnostics. |
| pcre | partial | 10 | `preg_match` | Rust regex engines with translated patterns. Some PCRE syntax and binary cases differ. |
| json | partial | 5 | `json_encode` | Encode, decode, validate and error reporting. Flag and object edge cases differ. |
| hash | partial | 7 | `hash` | One-shot and file digests, HMAC and comparison. No incremental context API. |
| random | partial | 7 | `random_bytes` | Bytes, integers and random helpers. No PHP seed control or sequence parity. |
| filter | partial | 7 | `filter_var` | Selected validation and sanitization filters and input helpers. |
| ctype | partial | 8 | `ctype_digit` | ASCII predicates only. |
| mbstring | partial | 15 | `mb_strlen` | UTF-8 strings. Width approximations, fixed internal encoding and limited conversion including Windows-1252. |
| iconv | partial | 1 | `iconv` | UTF-8, ASCII, ISO-8859-1 and Windows-1252. No transliteration. |
| session | partial | 22 | `session_start` | Locked local files, cookies, regeneration and selected custom handlers. No distributed storage driver. |
| PDO | partial | 1 | `pdo_drivers` | Native prepared statements and buffered results. Fetch styles and attributes are selective. |
| pdo_sqlite | partial | 0 | `class Pdo\Sqlite` | In-memory and authorized files, selected SQLite callbacks. |
| pdo_pgsql | partial | 0 | `class Pdo\Pgsql` | PostgreSQL via PDO, subject to network policy. |
| mysqli | partial | 42 | `mysqli_connect` | Rust MySQL client, buffered queries, prepared execution and get_result. No bound result variables or multi-result iteration. |
| SPL | partial | 9 | `spl_autoload_register` | Autoloading, objects, iterators, file classes, heaps and lists. Some iterator and reference semantics differ. |
| Reflection | partial | 0 | `class ReflectionClass` | Selected class, method, function and property metadata. Native signatures are incomplete. |
| curl | partial | 19 | `curl_init` | HTTP(S) over ureq. Buffered multi execution, limited options, callbacks only in multi mode, no proxy configuration or TLS verification bypass. |
| libxml | partial | 4 | `libxml_get_errors` | Request-local error collection. External entities stay disabled. |
| dom | partial | 0 | `class DOMDocument` | Trees, mutation, namespaces, XPath and limited canonicalization. Explicit ID attributes for lookup. |
| xml | partial | 17 | `xml_parser_create` | Bounded SAX parser, element, text and processing callbacks. No external entity or namespace declaration handlers. |
| SimpleXML | partial | 3 | `simplexml_load_string` | String and file parsing, DOM import and selected element APIs. |
| gd | partial | 23 | `imagecreatetruecolor` | JPEG, PNG, GIF and WebP, resampling, fills, PNG alpha and quarter turns. No general drawing or font API. |
| zlib | partial | 8 | `gzencode` | Buffered gzip, zlib and raw deflate operations. |
| tokenizer | partial | 2 | `token_get_all` | Lexer projection and token names. Token IDs and grammar coverage vary. |
| fileinfo | partial | 5 | `finfo_open` | Signature and text heuristics, no system magic database. |
| openssl | partial | 14 | `openssl_encrypt` | Selected AES modes, RSA key and signature APIs, X.509 parsing and randomness via Rust libraries. |
| yaml | partial | 3 | `yaml_parse` | Parse, parse file and emit with selected Symfony YAML classes. |
| xsl | partial | 0 | `class XSLTProcessor` | Default feature xsl3. Selected transformations, parameters and security controls. No EXSLT. |
| markdown-xml | implemented | 2 | `phc_markdown_to_xml` | Default feature. PHC helpers convert Markdown to XML or DOM. No PHP module name is advertised. |
| ndx | partial | 2 | `phc_ndx_call` | Optional capability-scoped outbound calls. ndx-ingress adds one function, phc_ndx_peer. |
| pdo_mysql, sqlite3, pgsql | unsupported | 0 | — | No MySQL PDO driver or standalone SQLite3 and PostgreSQL extensions. |
| intl, gettext, bcmath, gmp, sodium | unsupported | 0 | — | No corresponding modules. |
| xmlreader, xmlwriter, exif, imagick, zip, Phar | unsupported | 0 | — | Separate streaming XML, metadata, imaging and archive APIs are absent. |
| pcntl, posix, sockets, ftp, LDAP, FFI, Zend OPcache | unsupported | 0 | — | No native modules or dynamic loading. PHC has its own code cache. |

Other unlisted modules are unsupported. A function can be available while policy
denies its use. For example, mail delivery is unavailable and `mail()` returns
false. PHP 8 object close compatibility functions validate their handles. The
last reference owns cleanup. `clearstatcache()` needs no work because PHC
does not cache PHP file metadata. Compiled-code validation is a separate policy.

Use `phc -m`, `extension_loaded()`, `function_exists()` and
`get_defined_functions()['internal']` to inspect the installed binary.

To reproduce the per-module counts, run
`python3 scripts/verify-extension-matrix.py target/release/phc` with the PHP
8.4 reference modules installed. It compares every global name to the reference
ownership table plus the PHC-specific helpers.
