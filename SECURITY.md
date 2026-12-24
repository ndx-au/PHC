# Security policy

PHC is experimental. There are no supported stable releases; security fixes target
`main`. Run trusted applications under a dedicated unprivileged OS account. Do not
use PHC as a hostile multi-tenant code execution service.

Report suspected vulnerabilities through this repository's private GitHub security
advisory reporting facility when available. If it is unavailable, open an issue
requesting a private reporting channel without exploit details, credentials, or
private infrastructure names. Do not post secrets or production session data.

## Boundaries and limits

Workspace Rust forbids unsafe code. Dependencies can contain unsafe Rust and native
code, including bundled SQLite; this is not a claim about the entire dependency tree.
Filesystem operations use pinned directory capabilities; private upload grants allow
only the exact staged file to be read. Static routing rejects hidden and PHP targets,
including aliases. Network access and host environment visibility default to denied.
Allowed network access is broad: there is no destination-level SSRF policy.

Memory accounting is a conservative estimate, not an allocator or OS boundary.
Parsing, output, common native allocations, queues, bodies, connections, and caches
have explicit limits. Cancellation is cooperative. DNS, TLS/authentication, filesystem
operations, cryptographic work, and dependency cleanup may outlast a request timeout.
Use OS memory, CPU, file descriptor, disk and process limits and an external supervisor
for a hard service termination deadline. Never infer process isolation from HTTP 504.

File-backed SQLite is disabled in server mode unless `sandbox.allow_file_databases`
is explicitly enabled for a trusted application in an OS-isolated deployment. SQLite
opens database paths through its native VFS; directory capabilities do not cover those
opens. ATTACH/DETACH, extension loading and dangerous file-related SQL are denied.
In-memory SQLite remains available by default. PostgreSQL requires network opt-in.

Session files use PHC's stable sidecar lock protocol. Multiple PHC processes can share
one private session directory, but concurrent PHP-FPM access to that directory is
unsupported. Same-UID hostile processes and externally mutable deployment directories
are outside the intended trust boundary. Keep session storage outside allowed PHP
filesystem roots. Failed requests discard implicit session changes; an explicit
`session_write_close()` or successful regeneration is an earlier durable transition.

Per-client rate limiting is process-local and off by default. Clients sharing an IP
share a bucket. It is not a distributed abuse prevention or connection-level defense.
Reverse proxies must overwrite forwarded headers and restrict public metrics access.

See [operations](docs/operations.md) for configuration and lifecycle details.

## Security engineering evidence

The [security readiness assessment](docs/security/readiness.md) links PHC's threat
model, product control map, reproducible checks and remediation register. These are
repository-level engineering records, not ISO 27001 certification or SOC 2 attestation.
[Public development procedures](docs/security/development.md) define review, patch,
release and incident-coordination responsibilities; organisational ISMS records remain
outside this repository.

The [remediation follow-up](docs/security/followup.md) records additional session,
media/YAML/XML guards and release-verification tooling. Residual native decoder scratch
allocation and YAML parser event buffering remain an explicit high-priority release
blocker; tested input caps do not establish hard process memory or termination guarantees.
