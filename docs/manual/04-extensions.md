<!-- ndx-ste-mode: description -->
# 4. Built-in and Optional Extensions

PHC implements its standard library and extensions in safe Rust (`#![forbid(unsafe_code)]`).
Run `phc -m` to list the extensions compiled into your binary.

## Built-in Extensions

Every default `phc` build includes these native Rust extensions:

- **PDO and `mysqli`**: Supports SQLite, PostgreSQL, MySQL, and MariaDB, including prepared statements. Server mode requires `sandbox.allow_network = true` for TCP databases and `sandbox.allow_file_databases = true` for file-backed SQLite.
- **OpenSSL (`openssl_*`)**: Implements symmetric encryption and decryption (`openssl_encrypt`, `openssl_decrypt`, `openssl_get_cipher_methods`), signing and verification (`openssl_sign`, `openssl_verify`), key management (`openssl_pkey_*`), and X.509 parsing (`openssl_x509_parse`).
- **GD (`gd`)**: Supports PNG, JPEG, GIF, and WebP images, alpha blending, and rotation.
- **cURL (`curl_*` and `curl_multi_*`)**: Supports single and concurrent HTTP transfers. Outbound requests require `sandbox.allow_network = true` in server mode.
- **Binary packing (`pack` / `unpack`)**: Implements PHP binary format strings in safe Rust with PHP-compatible diagnostics on malformed formats.
- **Fileinfo (`finfo_*` / `mime_content_type`)**: Detects MIME types from file contents and buffers within the sandbox boundary.
- **XML, DOM, SimpleXML, and XPath 3.1**: Uses `xee-xpath` and `xot` for `DOMXPath::query()`, `DOMXPath::evaluate()`, `SimpleXMLElement::xpath()`, and namespace-aware DOM operations (`createElementNS`, `getElementsByTagNameNS`, `importNode`, `C14N`). `DOMDocument::loadHTML()` provides tolerant HTML parsing, and `xml_parser_*` provides streaming SAX parsing. External entity loading and network URI fetches are blocked by default.

## XSLT 3.0 (`xsl3` — enabled by default)

Default builds include the `xsl3` feature, enabling the `xsl` extension and the `XSLTProcessor` class backed by `xee-xslt` and `xot`.
When compiled with `--no-default-features` (without `xsl3`), `extension_loaded('xsl')` returns `false`.

`XSLTProcessor` supports `importStylesheet()`, `transformToXml()`, `transformToDoc()`, `setParameter()`, `getParameter()`, `removeParameter()`, and security preferences.
All stylesheet URI resolution (`xsl:include`, `xsl:import`, and `document()`) routes strictly through PHC's document-root sandbox policy.
Path traversal outside `allowed_roots` and external network fetches when `allow_network = false` fail closed with an explicit error.

```php
<?php
$xml = new DOMDocument();
$xml->loadXML('<doc><title>Hello PHC</title></doc>');

$xsl = new DOMDocument();
$xsl->loadXML('
<xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform">
  <xsl:template match="/doc">
    <h1><xsl:value-of select="title"/></h1>
  </xsl:template>
</xsl:stylesheet>
');

$proc = new XSLTProcessor();
$proc->importStylesheet($xsl);
echo $proc->transformToXml($xml);
```

## CommonMark XML 1.0 (`markdown-xml` — enabled by default)

Default builds include the `markdown-xml` feature, enabling `phc_markdown_to_xml()` and `phc_markdown_to_dom()` backed by `comrak`.
When compiled with `--no-default-features` (without `markdown-xml`), `function_exists('phc_markdown_to_xml')` returns `false`.

Both functions emit CommonMark XML 1.0 (`http://commonmark.org/xml/1.0`) and charge input and output bytes against the isolate memory budget.
Raw HTML in Markdown is stripped or escaped by default (`unsafe_html = false`).

Supported keys in the `$options` array:

- `gfm` (bool): Enables GitHub Flavored Markdown tables, strikethrough, task lists, and autolinks.
- `sourcepos` (bool): Adds `sourcepos` attributes to XML elements.
- `unsafe_html` (bool): Allows raw HTML blocks when set to `true` (default `false`).
- `front_matter_delimiter` (string): Strips front matter fenced by the given delimiter.

When both `xsl3` and `markdown-xml` are enabled, you can pipe Markdown directly into `DOMXPath` or `XSLTProcessor`:

```php
<?php
$dom = phc_markdown_to_dom("# Hello\n\n- One\n- Two\n", ['gfm' => true]);
$xpath = new DOMXPath($dom);
$xpath->registerNamespace('cm', 'http://commonmark.org/xml/1.0');
foreach ($xpath->query('//cm:item//cm:text') as $node) {
    echo $node->textContent, "\n";
}
```

## Brokered C1 reads (optional `ndx` feature)

Build with `cargo build --locked -p phc-cli --features ndx`. Binaries built
without the feature reject an `[ndx]` section. Keep ambient network and process
access disabled. Run the broker under a separate UID with its device state
outside PHP's filesystem roots. Use a canonical absolute Unix socket path in
a daemon-owned directory with no group or other write permission. PHC checks
the connected peer's UID. The socket itself can belong to the client.

Replace the example UID and device ID with the daemon UID and the authorized
provider's canonical device ID.

```toml
[sandbox]
allow_network = false
allow_proc_open = false

[ndx]
enabled = true
socket = "/run/broker/client.sock"
expected_broker_uid = 1001
timeout_ms = 1500
max_calls_per_request = 4
max_response_bytes = 65536

[ndx.operations.inventory-read]
target_device_id = "ndi:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbba"
service = "inventory"
action = "read"
consequence = 1
method = "GET"
path = "/items/{sku}"

[ndx.operations.inventory-read.params.sku]
kind = "segment"
max_bytes = 48
```

```php
<?php
try {
    $reply = phc_ndx_call(params: ['sku' => 'ABC-123'], operation: 'inventory-read');
    if ($reply['status'] === 200) {
        echo $reply['body'];
    }
} catch (PhcNdxException $e) {
    error_log($e->getCategory());
    http_response_code(502);
}
```

Only HTTP and FastCGI requests receive authority. CLI and worker bootstrap
calls throw `PhcNdxException` with category `policy`. Preload skips scripts with
top-level side effects. The exception extends `RuntimeException` and provides
`getCategory()`, `getWireCode()`, `isRetryable()` and `isAmbiguous()`. VM memory
and execution limits still terminate the request.

Use string keys and values. Each placeholder consumes one complete ASCII
segment. The default kind is `segment`. Stricter kinds are `decimal`, `uuid`
and `hex`. Each value is limited to 1–255 bytes. The rendered path supports
up to eight segments and 256 bytes. A request can issue 1–1024 calls as
configured. Each call has a timeout of 1–300000 ms subject to the remaining
request deadline. The decoded body limit is 1–1048576 bytes per call.

The response array contains an integer `status`, binary string `body` and
lowercase `headers`. Only `content-type`, `etag`, `cache-control`, `retry-after`,
`x-request-id` and `x-ndx-operation-id` are exposed. Repeated cache directives
are joined with a comma and space. Conflicting singleton values and compressed
responses fail closed.
