<!-- ndx-ste-mode: description -->
# 3. Production Deployment and Sandbox

PHC runs with a deny-by-default security posture for production HTTP and FastCGI workloads.
This chapter covers `phc.toml` configuration, sandbox boundaries, reverse-proxy FastCGI routing, and supervised workers on Linux, OpenBSD and macOS arm64.

## `phc.toml` Reference

`phc serve` reads `phc.toml` from the given directory or file path.
Relative paths inside `phc.toml` resolve against the directory that contains `phc.toml`.

```toml
[http]
enabled = true
listen = "127.0.0.1:8080"
document_root = "public"
front_controller = "index.php"
# Optional process-local per-client token bucket (0 disables):
requests_per_second = 0
request_burst = 20
rate_limit_clients = 10000
# Optional FastCGI listener for nginx or Caddy:
# fastcgi_listen = "127.0.0.1:9000"

max_body_mb = 32
max_upload_mb = 16
buffer_budget_mb = 64
max_in_flight = "auto"
max_connections = "auto"

[runtime]
backend = "threads"
workers = 8
php_stack_mb = 4 # default
queue = "auto"

[code]
validation = "checked"
revalidate_ms = 0
cache_mb = 128
preload = ["src/autoload.php"]

[limits]
request_timeout_secs = 30
request_memory_mb = 128
max_ticks = 200000000
max_call_depth = 8192

[sandbox]
allow_network = false
allow_proc_open = false
allow_file_databases = false
# Empty allowed_roots defaults to the parent of document_root.
# allowed_roots = ["/srv/app"]
# Default env_allowlist is empty (deny all host env vars).
# env_allowlist = ["APP_*", "PATH"]
# [sandbox.env]
# APP_ENV = "production"
# env_file = ".env"

[php.session]
# save_path = "/var/lib/phc/sessions"
name = "PHPSESSID"
cookie_httponly = true
cookie_samesite = "Lax"

[php.ini]
display_errors = "0"
# date.timezone = "UTC"
```

## Deny-by-Default Sandbox

PHC applies these defaults to every server isolate:

- **Network disabled**: Outbound connections (`curl_*`, PDO PostgreSQL/MySQL, `fsockopen`, URL wrappers) fail until you set `sandbox.allow_network = true`.
- **Empty environment allowlist**: `getenv()` does not read host environment variables until you list them in `sandbox.env_allowlist` or define them under `[sandbox.env]`.
- **Document-root filesystem boundary**: When `sandbox.allowed_roots` is empty, file access stays inside the parent directory of `document_root`.
- **File-backed SQLite disabled**: Server mode blocks file-backed SQLite databases until you set `sandbox.allow_file_databases = true`.
- **Subprocesses disabled.** Only set `sandbox.allow_proc_open = true` for trusted code. A child process runs with host privileges outside the PHP sandbox. The CLI permits subprocesses by default. Use `phc -d phc.allow_proc_open=0 script.php` to disable them. PHP cannot change `phc.*` or `allow_url_fopen` with `ini_set()`.
- **Static file protection**: PHC never serves `.env`, `.git`, upload staging files, or `.php` source files as static assets.
- **Proxy header trust**: PHC honours `X-Forwarded-For` and `X-Forwarded-Proto` only from addresses in `trusted_proxies` (loopback by default).

## FastCGI Behind nginx or Caddy

PHC includes a native FastCGI listener (`fastcgi_listen`).
PHC ignores `SCRIPT_FILENAME` sent by the upstream reverse proxy and always resolves scripts under `document_root`.

<!-- ndx-ste-mode: procedure -->
### Connect nginx to PHC FastCGI

Add a `location` block that forwards PHP requests to `fastcgi_listen`:

```nginx
location / {
    include fastcgi_params;
    fastcgi_param REQUEST_URI $request_uri;
    fastcgi_pass 127.0.0.1:9000;
}
```

### Connect Caddy to PHC FastCGI

Add a `php_fastcgi` directive to your `Caddyfile`:

```caddyfile
example.com {
    root * /srv/app/public
    php_fastcgi 127.0.0.1:9000
    file_server
}
```

<!-- ndx-ste-mode: description -->
## Supervised workers

Use `phc check --config phc.toml` to see the resolved capacities and configured
OS enforcement before starting. See the [supervision guarantees](../decisions/p33-config-ipc-capabilities.md)
for the startup fields and per-slot metrics.

PHC uses dedicated PHP threads by default. Supervision runs each slot in a
separate process with its own PHP thread. Both backends support checked and
immutable code. The frontend owns the listeners, admission and deadlines.
It retires a worker on deadline, cancellation or IPC failure and starts a
replacement when the slot is next needed. An HTTP dispatch deadline returns
504. Loss of a worker during execution normally returns 500. Shutdown lets
accepted requests finish within `shutdown_grace_secs`.

### OpenBSD 8.0 amd64

```toml
[runtime]
backend = "supervised"
[supervision]
memory_mb = 256
```

Each worker starts in a separate process group and sets both soft and hard
`RLIMIT_DATA` before creating its PHP thread or running bootstrap code. Leave
room for the stack, runtime and native allocations. A limit above the service
account's hard limit or too small for startup can prevent the worker from
becoming ready. Allocation failure can abort the worker. PHC sends SIGKILL
to the worker group on retirement and reaps the worker. Keep subprocesses
disabled for untrusted code. The data limit applies to each process separately,
and a subprocess that leaves the group can escape group termination.

Start PHC from a stable, trusted executable path. Replacements reopen that
path. Keep the executable in place until the service has drained and restart
the service when upgrading. OpenBSD rejects `supervision.cgroup`.

### macOS arm64

Build with the pinned Rust 1.89.0 toolchain and the Apple command line
developer tools. Run `cargo build --locked --release -p phc-cli` and use
`target/release/phc`. The default backend runs dedicated PHP threads.
For process isolation, set `backend = "supervised"` under `[runtime]` and leave
`supervision.cgroup` unset. Keep the executable at a stable, trusted path.

Each slot has a private Unix stream and its own process group. On a deadline
or crash the parent kills the group and reaps the leader. Keep subprocesses
disabled for untrusted workloads. A descendant can leave the group.

**Memory monitoring is best effort.** On macOS 27.3 arm64, setting both soft
and hard limits to 64, 128 or 256 MiB returned `EINVAL` for both `RLIMIT_DATA`
and `RLIMIT_AS`. The parent instead waits 20 ms between invocations of
`/bin/ps` per slot, including idle slots. It kills the group if the leader's
RSS exceeds `supervision.memory_mb` or a sample fails. The memory limit metric
reports that configured threshold. Sampling adds process overhead, excludes
descendant memory and can miss brief spikes. A worker can overshoot or exhaust
host memory before detection. Keep the cooperative PHP budget
`limits.request_memory_mb` enabled and allow headroom for native allocations.
Use a host with enforced memory isolation when a hard cap is required.

### Linux

Set `runtime.backend = "supervised"` and `supervision.cgroup` to the absolute path of a delegated cgroup v2
subtree to enable supervision.
PHC creates a leaf per slot, sets `memory.max`, disables swap for the leaf,
enables group OOM handling and uses `cgroup.kill` on retirement. Worker
replacement uses `/proc/self/exe`.

#### WSL2

With `systemd=true` under `[boot]` in `/etc/wsl.conf`, WSL2 supports supervised
workers using the delegated cgroup v2 setup above. Keep Unix sockets and
runtime state on the distribution's native ext4 filesystem. NDX authenticates
peers there with `SO_PEERCRED`. Binding an `AF_UNIX` socket on Windows DrvFs
(`/mnt/c`) can fail with `EOPNOTSUPP`.

Create socket parent directories with mode `0700` or `0755`. Ubuntu's default
umask of `0002` can produce `0775`, which PHC rejects because the group can
write to the directory.

### Memory settings and metrics

On all three systems `supervision.memory_mb` accepts 32 to 4096 MiB per slot
and defaults to 256. On OpenBSD, leave at least 48 MiB above
`runtime.php_stack_mb` for allocations charged against `RLIMIT_DATA`.
The default 4 MiB PHP stack needs a worker limit of at least 52 MiB. Test stack depth
and peak memory with the application workload. This is separate from the PHP request budget in
`limits.request_memory_mb`. Health reports `backend` as `supervised`. Metrics include
`phc_supervised_worker_memory_limit_bytes` and
`phc_supervised_worker_replacements_total` per slot. Only Linux exposes
cgroup memory usage, peak usage, population and kernel OOM kills. OpenBSD
omits those series because allocation failures do not provide these counters.

## Operational Endpoints

PHC exposes two operational HTTP endpoints:

- `GET /_phc/health`: Returns public JSON health status.
- `GET /_phc/metrics`: Returns Prometheus text metrics, restricted to clients in `ops_allow`.

## Outbound NDX operations

Build with `--features ndx`. Configure the broker socket in a protected directory owned by the daemon UID. Replace the sample target and UID with the enrolled device and daemon account. The broker must also authorize the service and action.

```toml
[ndx]
enabled = true
socket = "/run/broker/client.sock"
expected_broker_uid = 1001
timeout_ms = 1500
max_calls_per_request = 4
max_response_bytes = 65536

[ndx.operations.adjust]
target_device_id = "ndi:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbba"
service = "stock"
action = "adjust"
consequence = 2
method = "POST"
path = "/items/{id}"
max_request_bytes = 16384

[ndx.operations.adjust.params.id]
kind = "decimal"
```

Use `phc_ndx_invoke(operation: 'adjust', operationId: $id, jsonBody: '{"delta":1}', params: ['id' => '42'])` inside a request. Pass strings for all scalar arguments. Choose a stable application operation ID of 1–128 ASCII letters, digits or `._:-`. Each C2 operation requires a non-read lowercase action and a request limit of 1–262144 bytes. PHC validates UTF-8 and JSON before requesting a nonce. For C1 reads configure `GET`, `read`, consequence 1, omit the request limit and call `phc_ndx_call($operation, $params)`.

A successful exchange returns `status`, `headers` and `body`. Check the status for application errors such as a conflict. PHC sends at most one broker POST per call. If `PhcNdxException::isAmbiguous()` is true, the service may already have committed the write. Reconcile with the service before retrying. Only repeat a request against a receiver with durable deduplication, using the original ID, path and exact JSON bytes. `getCategory()` describes the failure independently of delivery. Broker saturation returns `rate_limited` and wire code `LIMIT`.

The metrics endpoint reports calls, elapsed seconds, failures and ambiguous writes by configured operation and class. Unknown names share one label. Supervised workers report their counts when returning a result, so a worker killed mid-request can lose observations for that request.

## Verified Unix ingress

Build with `cargo build --locked -p phc-cli --features ndx-ingress`. This
also enables the outbound extension. An ingress-only backend can omit the
outbound operations and broker settings. For example, configure a single
service as follows.

```toml
[http]
document_root = "public"
enabled = false

[sandbox]
allow_network = false

[ndx.ingress]
enabled = true
socket = "/run/example/ingress.sock"
expected_adapter_uid = 1001

[ndx.ingress.services.inventory]
service = "inventory"
action = "read"
consequence = 1
method = "GET"
path = "/items/count"
handler = "index.php"
```

HTTP defaults to enabled. With HTTP off, omit `--listen` and enable FastCGI
or ingress. Omitting `fastcgi_listen` in this example leaves no TCP listener.
Use a canonical absolute socket path in a directory owned by root or PHC
without group or world write permission. Grant the adapter search access and
socket write permission through the host's ownership and permission settings.
Configure the adapter's `--ingress` file with the same service, action,
consequence and socket target, the signed overlay port, protocol 6 and
`expected_target_uid` set to the PHC UID. Set `expected_adapter_uid` to the
adapter UID. Only trusted processes may run under that identity. PHC refuses
to take over an existing socket. After an unclean shutdown, verify the old
process has stopped before removing any stale socket.

PHC matches the exact method, path and service tuple. The relative handler
must name an existing PHP file under the document root without symlinks or
hidden components. Ingress never serves static files or operations endpoints.
PNX1 supplies the device and network but no IP endpoints. PHC omits TCP
address variables, ignores proxy headers and rate limits by network and device.

Use `phc_ndx_peer()` for the verified caller. It returns a fresh array with
`device_id`, `network`, `incarnation`, `capability`, `grant`, `generation`,
`expires_at`, `service`, `action`, integer `consequence` and, for writes,
`operation_id`. Generation and expiry are decimal strings. The corresponding
`PHC_NDX_*` server variables are string copies. The function returns null
in CLI, bootstrap, HTTP and FastCGI contexts. Treat a disconnect as a possible
committed write. See the [SQLite reconciliation example](../../examples/ndx-php-to-php/README.md).

When an operations endpoint is enabled, `phc_ndx_ingress_rejections_total`
counts rejected connections, protocol errors and denied bindings.
`phc_ndx_ingress_disconnects_total` counts adapter disconnects during dispatch.
Neither counter uses per-caller labels.
