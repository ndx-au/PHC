# PHC security engineering procedures

Public product procedures established by this readiness change. They describe required
future practice; they are not evidence that reviews, response exercises or releases
have already occurred. Organisational ISMS policies and confidential records stay outside
this repository. See [SECURITY.md](../../SECURITY.md) for reporting.

## Changes and code review

Before changing a host-facing interface, identify attacker-controlled input, authority
being granted, memory/CPU/disk amplification, cancellation points and error destinations.
Update the [threat model](architecture.md) for a changed boundary. Keep fixes small and
include a regression that fails under the prior behaviour where practical.

Review must preserve workspace `unsafe_code = "forbid"`, dedicated PHP execution
threads, server deny defaults, document-root FastCGI routing, capability filesystem
operations, private upload/session handling and bounded cross-request state. Dependencies
may contain unsafe/native code; assess that separately. Do not replace an actual open
with a check followed by ambient filesystem access. Audit DNS, SQL, callbacks, parser
recursion, decompressors and image/XML/YAML extensions as host interfaces too.

For each PR record the affected boundary, test commands/results, compatibility changes,
remaining risks and linked remediation IDs. Security-sensitive changes need a second
maintainer review before merge; repository administrators must configure and demonstrate
the required review/CI gates (R09). This text alone does not enforce them. Fixes should
use the same checks as features. Emergency exceptions need an accountable approver,
reason, expiry and follow-up; keep sensitive details in private incident records.

Agent commits and tags must use the required agent identity and signing environment
specified by repository instructions. Verify signatures and identity before release.
Never bypass signing or lower lint/security policies to produce a green build.

## Dependencies and patching

Keep Cargo.lock in review. For an addition/update inspect upstream project, maintenance,
license, build scripts, native components, default features and new host I/O. Review
[deny.toml](../../deny.toml) and [dependency notes](../dependencies.md); source allowlists
and checksums do not prove trusted authorship. No blanket advisory ignores. Any scoped
exception needs exploitability analysis, accountable owner, review/expiry date and
replacement or mitigation plan. Review maintenance warnings, not just vulnerability exits.

CI runs pinned cargo-audit/cargo-deny and redacted history scanning on changes, with a
weekly/manual refresh for new advisories. Maintainers triage new findings before the next
release; an exploitable high/critical finding blocks release until fixed or explicitly
risk-accepted by the accountable owner. Assign actual response SLAs and backup ownership
in organisational records rather than inventing staffing commitments here.

## Security testing

Run `scripts/security-check.sh` with pinned scanner versions from CI available on PATH.
It fails if a gate or scanner is missing. Use a separate CARGO_TARGET_DIR when another
build is running. Full tests include deterministic mutation fuzz smoke for PHP syntax,
FastCGI parameters and path containment. These are reproducible bounded input mutations,
not coverage-guided fuzzing or a coverage claim. Keep discovered crash inputs synthetic
and public-safe, turn them into regressions, and track sustained fuzzing as R06.

Use temporary directories and disposable databases only. The independent
`scripts/test-postgres.sh` harness provisions PostgreSQL and TLS fixtures. Live PHP
reference checks and redacted secret scanning are separate CI jobs/steps; the local
security command does not pretend to replace those. Never run generated PHP code,
load tests or fault injection against production. Apply a wall-clock/process limit to
long campaigns. Miri is not proof about dependency/native C behaviour or the sandbox.

Parser tests cover bounded recursion and malformed input; filesystem tests must include
traversal, symlink alias/replacement and checks followed by capability opens. New outbound
paths need denial-before-I/O tests. Test environment overrides without changing process
environment in a multithreaded test process. Exercise denied and opted-in paths separately.

## Release integrity

A manual attestation workflow now exists, but an operating release-attestation pipeline
is not yet established (R08). Before publishing:

1. Define supported target/compiler combinations and identify the exact reviewed commit.
2. Require current format/clippy/test, differential PHP, disposable PostgreSQL/TLS,
   audit/deny and redacted secret results for that revision. Resolve critical/high risks
   or record explicit acceptance with deployment restrictions.
3. Build from the locked graph on a controlled runner. Package both project licenses and
   required dependency notices. Generate a release inventory/SBOM and checksum manifest.
4. Sign or attest artifact digests using an approved release identity. Keep publishing
   and identity-token permissions confined to the release job. Protect release refs and
   environments independently of untrusted PR code; never use `pull_request_target` to
   execute untrusted changes with secrets.
5. Independently download and verify the digest, provenance identity, target and licenses.
   Retain the workflow run, source revision, tool versions, lockfile hash and verification
   result. A signed source commit is not a binary provenance statement.

See GitHub's [artifact attestation guidance](https://docs.github.com/en/actions/how-tos/secure-your-work/use-artifact-attestations/use-artifact-attestations)
when implementing the future pipeline. No artifact was published by this assessment.

## Configuration and operation

Server defaults: loopback listener, fresh isolates, network/file-backed SQLite disabled,
empty host env allowlist, app directory (document-root parent) filesystem access,
HttpOnly/SameSite=Lax session cookies with Secure inferred from trusted HTTPS, and hidden
error output. Rate limiting and completion logs are off unless configured. Proxy trust
and metrics allowlists initially include loopback. CLI/library defaults intentionally
permit ambient filesystem/environment/network access; embedding hosts must set policy.

Applications own authentication, authorization, CSRF, uploaded content validation and
secret handling. Operators own TLS, destination firewall, immutable source, private
storage outside PHP roots, quotas, backups, log access/retention, monitoring and supervisor
kill limits. Do not put secrets in the static document root. See [operations](../operations.md)
and the [architecture limitations](architecture.md). New security defaults require tests
and documented migration behaviour; compatibility is not a reason to silently grant authority.

## Vulnerability coordination and incident responsibilities

Use the private reporting route in SECURITY.md; verify it is enabled (R09). Do not put
unpatched exploit payloads, secrets, customer data or private deployment details in public
issues/progress. A maintainer receiving a report should establish a private case, acknowledge
it, nominate a coordinator and backup, reproduce in a disposable environment, assess impact
and affected releases, and agree communication with the reporter.

The coordinator assigns fix/review/release work, preserves minimal relevant evidence with
access controls, and involves the operator for containment or credential rotation. Operators
own deployed-service containment, customer/regulatory notification decisions and restoration;
maintainers own product investigation, patches and public-safe advisories. Escalate to the
accountable organisational security owner if scope/impact or release decisions are unclear.
Actual people, contact paths, response clocks and escalation coverage must be assigned
outside this public repository. No on-call coverage is implied by this procedure.

Publish a tested fix and coordinated advisory with affected/fixed versions and deployment
mitigations when appropriate. Record follow-up tests, dependency actions and lessons without
private case details. Exercise reporting/response and restoration periodically; no exercise
was established by this review. Keep private evidence retention/legal decisions organisational.

## Evidence and traceability

For each assurance claim link code, named tests, enforcement configuration and dated results.
Use `python3 scripts/security-evidence.py` to produce a source/configuration hash inventory
without collecting environment values, logs, .env files or private planning inputs. Review
any exported output before sharing. This manifest does not run checks or attest a build.
Attach sanitised command exits and CI run URLs against the exact revision and manifest.

Append Dot Progress entries for meaningful changes; never edit committed entries. Keep
remediation decisions and roadmap acceptance gates current. Revalidate evidence after code,
lockfile, compiler, configuration or dependency-policy changes. Do not infer a successful
hosted run from workflow YAML, or an operating period from one successful test execution.

## Follow-up implementation notes

Coverage-guided targets and the manual release evidence pipeline are now implemented;
see [fuzz instructions](../../fuzz/README.md), [release workflow](../../.github/workflows/release-evidence.yml)
and [follow-up verification](followup.md). Their existence does not establish hosted
operation, independent reproducibility, complete coverage or organisational approval.

`release-build.sh NEW_DIRECTORY` builds with the locked graph, stable source epoch and
source-path remapping, and emits a resolved SPDX inventory, registry checksums, available
top-level dependency notices, both project licenses, build/source hashes and SHA256SUMS.
The SPDX inventory includes resolved build/dev packages and may overapproximate actual
linked contents; notice copying is not a complete legal review. Independent clean builds
must still be compared before claiming reproducibility.

Set `PHC_RELEASE_SIGNING_KEY` to an approved SSH signing key/agent public-key path for an
optional local signature in the `phc-release` namespace. Verify with:

```sh
python3 scripts/release-evidence.py verify --directory BUNDLE_DIRECTORY --public-key TRUSTED_PUBLIC_KEY
```

The verifier requires an explicit trust key and rejects unsigned, tampered, extra-file,
wrong-key and traversal manifests. Do not infer release authority merely from a valid
local agent signature. The hosted workflow instead attests SHA256SUMS using its workload
identity; verify that attestation's repository/workflow/ref and then every bundle checksum.
No remote attestation or public release was created by this work. Protect main/release
permissions and verify provider/plan availability before treating the workflow as an
operating control.
