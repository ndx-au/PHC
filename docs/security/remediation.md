# Security remediation register

Updated 2026-10-26. Severity describes product impact under the stated deployment assumptions;
priority also accounts for exposure and verification gaps. Owners below are suggested
roles, not appointments. Closed means the scoped correction has a passing regression,
not that its entire control family is complete. See [evidence](evidence.md).

| ID | Scope / affected component | Severity / priority | Exploitability / exposure | Release blocker | Disposition and remaining action | Suggested owner | Verification requirement |
|---|---|---|---|---|---|---|---|
| R01 | Product / VM decoder | High / P1 | Crafted serialized input passed to PHP or session decode | No; scoped correction retained | Closed for stack-budget guard; tested deep payload and normal decoding. Other platforms still require verification. | Runtime maintainer | security::deeply_nested_unserialize_respects_native_stack_budget; serialization compatibility |
| R02 | Product / environment | Low / P2 | Application calls or reflects runtime-user information | No | Closed: USER obeys allowlist and overrides; generic denied fallback. | Extension maintainer | Denied/injected/allowed USER regression |
| R03 | Product / FastCGI | Medium / P1 | Malformed records from an allowed proxy peer; not arbitrary public HTTP bytes | No for covered cases | Closed for complete parameter decoding, duplicate/control and sequence rejection. Broader state-machine tests remain R06. | Server maintainer | FastCGI unit/duplex tests; document-root e2e; guided parameter target |
| R04 | Product / sessions and serialization | High / P1 | Application-controlled persistent session payload grows across requests | No for bounded storage paths | Closed for capped reads/writes: 16 MiB ceiling, remaining-memory share, regular-file/no-follow read, metadata plus capped stream read; serializer preflight rejects oversized output before persistent replacement. Custom callbacks still execute under general VM limits. | Session/runtime maintainer | Sparse/growing-reader tests; original survives oversized write/serialization; full session compatibility |
| R05 | Product / native SessionHandler | Medium / P1 | Concurrent requests use base handler methods on same session ID | No for native protocol | Closed for native methods using stable sidecar locks, including direct calls and reuse of locks owned by the current PHP thread during start/regeneration. A standalone read/modify/write outside session_start is not an atomic transaction. Arbitrary third-party handler implementations remain application responsibility. | Session maintainer | Own/other-thread lock regression, cross-process CLI session test, custom-session-handler fixture; failure tests |
| R06 | Product assurance / fuzzing | Medium / P2 | Coverage gap; no standalone exploit asserted | Conditional: any discovered crash blocks release | Partial: four ASan/libFuzzer targets, pinned nightly/tool/runtime and mutation smoke. The 2026-10-26 FastCGI startup abort (SQLite `aiOff` ODR, both registrations at one address) does not reproduce on libsqlite3-sys 0.39.1: a 5-second four-target run exits 0 with ODR detection left on. Sustained campaigns, protocol framing, HTTP/2, multipart and a measured coverage baseline remain open. | Testing/security maintainer | Seed, duration, execution/coverage feedback and exits in verification record; crash replay before closure |
| R07 | Deployment / egress and native execution | Medium / P2 | Trusted app opts into broad network access or performs blocking native work | Yes if deployment restrictions are absent | Documented prerequisite, not risk acceptance: unprivileged OS isolation, destination firewall where needed, supervisor/memory/CPU/disk limits and verified TLS. Network-denial defaults retained. Native DNS/TLS/crypto/I/O do not have a hard termination guarantee. | Runtime maintainer + operator | Network/env/filesystem denial tests; disposable TLS/cancellation tests; operator settings evidence |
| R08 | Product release / hosted distribution | Medium / P1 distribution gate | Consumer receives substituted or incorrectly attributed artifacts | Yes for public distribution until hosted verification | Partial: locked/remapped local build, resolved SPDX inventory with registry checksums/notices, complete manifest, explicit SSH signing/verification with tamper tests, and pinned manual main-only attestation/artifact workflow. Independent clean rebuild comparison and an exercised protected hosted attestation/consumer flow remain unverified. | Release maintainer | Local signed bundle verify; tamper/wrong-key/unsigned/traversal tests; external attestation identity/digest; independent rebuild comparison |
| R09 | Hosted repository / organisation | Medium / P1 | Unauthorised access, gate bypass or failed reporting/retention | Operational/distribution gate; not a runtime vulnerability | Open outside source: verify required CI/reviews, protected refs, private reporting, access lifecycle, backups and retention; do not infer hosting settings from YAML. | Repository administrator | Dated private settings/access/reporting evidence; demonstrated bypass rejection |
| R10 | Product dependencies | High corrected; maintenance Medium / P2 | Untrusted XML attributes formerly hit vulnerable dependency; YAML backend maintenance risk persists | No known matched vulnerability after clean scans; maintenance decision remains | XML advisory matches corrected in quick-xml 0.41.0. Deprecated serde_yaml/unsafe-libyaml replaced with MIT/Apache-2.0 saphyr/saphyr-parser 0.3.1; ordered-float locked to 5.3.0 for Rust 1.88. Scanner lookahead is explicitly charged before parsing. Fresh production audit/deny passed; fuzz graph separately locked/audited. BSL-1.0 tooling policy retained. | Dependency maintainer | Fresh audit/deny for both graphs; maintenance review; XML/YAML tests |
| R11 | Organisation / ISMS and service controls | Governance / P1 | Missing organisational governance or unsupported assurance claims | Blocks certification/attestation claims; separate from product code release | Open outside PHC: accountable scope/risk owners, SoA/risk treatment, people/access/suppliers, incident/continuity exercises, internal audit, management review and operating-period evidence. Suggested roles here are not appointments. | Accountable organisational security owner | Private organisational evidence and appropriate independent assessment |
| R12 | Product / decompression | High / P1 | Application decompresses attacker-controlled bytes | No for covered paths | Closed: read at most cap + 1, reject excess, clamp requested length to remaining-memory share/32 MiB. CPU/native cleanup remains subject to R07. | Extension maintainer | Counting reader plus gzip/deflate/zlib expansion regression |
| R13 | Product / media, YAML and XML | High / P1 | Untrusted media/YAML/XML or application-created expanding structures | YES: residual native resource assurance | Partial: fixed-header image dimension parsing before any decoder construction, decode/create/resize reservations, capped file input and encoded output. Metadata-only queries avoid profile/text decompression. Maintained YAML event pull adapter bounds nodes/bytes/depth, charges input before scanner lookahead, and charges aliases/anchors before cloning; emission bounds output/tagged-object cycles. XML bounds tree count/depth/copy growth and rejects self-append. Important correction: XmlNode children are owned values, not a cyclic Rust graph. Decoder scratch limits are best-effort; YAML scanner flow-key lookahead can precede event delivery and is conservatively limited by the input charge. Hard whole-process allocation/deadline guarantees remain unproven. Keep OS isolation and this blocker until backend/platform stress evidence or stricter implementations justify closure. | Extension/runtime maintainer | Media rejection/positive cases, YAML depth/alias/cycle tests, XML depth/self-copy tests, file sandbox regression and guided native inputs; bounded subprocess/platform validation still required |
| R14 | Product engineering / lint gate | Low / P1 gate | Assurance gate failure; no semantic exploit established | No; scoped lint gate corrected | Closed for the current checkpoint: private-property conditions use equivalent short-circuit if/let chains. Strict workspace/all-target Clippy passes on Rust 1.88.0, installed stable 1.97.1 and the explicit hosted compiler 1.99.1. Hosted stable additionally exposed deprecated PostgreSQL fetch_update; an equivalent compare-exchange loop preserves the capacity bound and memory ordering on Rust 1.88. No suppression or visibility/evaluation-order change. Keep individually documented argument-count exceptions only. Hosted CI and later dependency updates still require their own checks. | Runtime/compatibility maintainer | Strict clippy in minimum + stable lanes; full PHP compatibility and security regressions |

P1: address before production security claims or explicitly accept with accountable
owner and deployment restrictions. P2: scheduled hardening; prioritise before broader
exposure. No critical exploit was established; this is not an exhaustive penetration
test. Do not downgrade unresolved findings merely because the Rust code is memory safe.


## Follow-up disposition

R04 and R05 have scoped product corrections in this follow-up. R13 remains an explicit
high-priority product release blocker, even though several material allocation/recursion
risks were reduced. R08 and R09 remain distribution/operating assurance gates. R11 is an
organisational ISMS dependency, never a repository certification claim. No risk acceptance
was inferred from missing evidence or from a suggested owner.


### R13 closure work

The supervised Linux pilot ran the fixed adapter corpus via HTTP, including
PNG, WebP, JPEG and GIF round trips, YAML event and alias limits, XML tree
copying, decompression and oversized session reads. All 16 responses matched
their expected outputs, and the same worker served a health probe after each
case. The worker's cgroup peaked at 15.9 MiB against a 96 MiB ceiling and its
peak process RSS was 28.2 MiB. The independent worker fault probe exercised
the hard ceiling and restart path. [Supervised HTTP adapter evidence](native-supervised-http-linux-x86_64-2026-11-20.json).

1. Validate the maintained YAML pull adapter and its conservative input/lookahead
   charge on every supported platform. Event/node/alias clone budgets now precede
   value construction; scanner lookahead is not assumed to be constant. Preserve
   tags/aliases and file sandbox behaviour when changing these limits.
2. Validate allocation limits, header parsing and scratch buffers for every enabled
   image format. Use fail-closed format restrictions or process isolation where strict
   limits cannot be demonstrated; do not infer a hard cap from `max_alloc`.
3. Run synthetic malformed/expanding cases in disposable subprocesses with explicit OS
   memory/CPU/deadline bounds, recording peak use, response/failure and cleanup on the
   supported deployment platform. Tests must not attempt OOM against a shared host.

These actions need an accountable runtime/security owner. OS deployment restrictions
are still required and do not constitute an implicit product risk acceptance.


## Worktree integration checkpoint — 2026-10-26

At handover the core workspace had 229 passing tests and six explicit ignores;
the release corpus had 59 passes and one missing-database prerequisite. The
[committed-source integration record](integration-2026-10-26.md) supersedes those
counts and includes the later PostgreSQL admission correction.
The integration refresh closes R14: both strict Clippy lanes pass, the five
PostgreSQL/TLS tests pass, and all 60 database-enabled corpus cases and PHP
oracles pass. These refresh results supersede the handover lint/prerequisite
status. A new isolated ASan run
passed the parser target, then FastCGI startup aborted on SQLite aiOff ODR
registrations; the cause is unclassified and later targets were not run. Do not
suppress that report or claim a current green guided campaign. R13 and external
release/governance gates remain open. These are source-checkpoint results, not
production release approval.
