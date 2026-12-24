# Product engineering control map

2026-10-25. Engineering crosswalk, not a Statement of Applicability, compliance
opinion, SOC 2 report or ISO certificate. Descriptions below are original summaries;
control identifiers refer to ISO/IEC 27001:2022 Annex A and the corresponding
ISO/IEC 27002:2022 guidance. Selection needs the organisation's risk assessment.
SOC identifiers refer to the Security common criteria, not optional category coverage.
Mappings express relevance, not equivalence or satisfaction of the full criterion.

Sources: [ISO 27001](https://www.iso.org/standard/27001),
[ISO 27002](https://www.iso.org/standard/75652.html),
[AICPA Trust Services Criteria](https://www.aicpa-cima.com/resources/download/2017-trust-services-criteria-with-revised-points-of-focus-2022).
A qualified reviewer should validate the crosswalk against licensed current standards
and the eventual assessment scope. No ISO text is reproduced.

## Status vocabulary and evidence rules

- **V — Implemented and verified:** the narrow repository claim has source inspection
  and a passing reproducible local check listed in [evidence](evidence.md).
- **U — Implemented but insufficiently verified:** code/config exists; relevant execution,
  platform, fault or operating-effectiveness evidence is missing.
- **P — Partially implemented:** some practice/evidence exists; material gaps remain.
- **N — Not implemented:** no implementation/evidence established in this review.
- **NA — Not applicable:** excluded only for this repository scope, with rationale.
- **O — Organisational responsibility outside PHC:** requires people, hosting or operating
  evidence; documentation in this repository is not proof of execution.

A V in a row applies only to its stated narrow claim. It does not mean the complete ISO
control or SOC criterion is verified. CI below means configured enforcement; hosted
runs and required-merge settings were not verified. E-identifiers link to the evidence index.

## Engineering controls

| ISO identifier(s) | SOC Security relevance | PHC-specific claim and implementation evidence | Automated verification | CI enforcement | Status; gap / priority |
|---|---|---|---|---|---|
| A.8.25, A.8.27, A.8.28 | CC5.2, CC8.1 | Workspace forbids unsafe; execution isolated to dedicated PHP threads (E01, E03). | Compiler enforces lint; pool saturation/panic tests. | Clippy/test lanes. | V for workspace rule and tested pool behaviour; dependency/native code and full SSDLC are outside claim. P1/R07. |
| A.8.26, A.8.27 | CC3.2, CC3.4 | PHC architecture, assumptions and threat scenarios documented (E02). | Manual source-to-model review; no model completeness test. | No semantic threat-model gate. | P; reviewer approval and periodic review evidence needed. P2/R06. |
| A.8.3, A.8.22, A.8.27 | CC6.1, CC6.6 | Server filesystem authority uses pinned directories; check/open race test (E04). | `authorized_open_cannot_follow_replaced_parent_outside_root`, traversal tests. | Workspace tests. | V for tested confinement; hostile same-UID and native SQLite excluded. P1/R07. |
| A.8.20, A.8.21, A.8.26 | CC6.6, CC6.7 | Document-root routing ignores external SCRIPT_FILENAME (E05). | `fastcgi_routes_through_own_docroot`; path mutation containment. | Workspace tests. | V for routing contract; proxy access restriction operated externally. P2/R06. |
| A.8.26, A.8.28, A.8.29 | CC6.6, CC7.1 | Full FastCGI parameter validation and sequencing rejection (E05). | FastCGI malformed/duplicate/truncated/duplex tests and mutation round trips. | Workspace tests. | V for enumerated cases; broader protocol-state fuzzing missing. P2/R06. |
| A.8.9, A.8.3 | CC6.1, CC6.7 | Empty server env allowlist; overrides scoped to isolate; USER runtime-info bypass corrected (E06). | Server defaults e2e; denied/injected/allowed USER regression. | Workspace tests. | V for these access paths; CLI default is broad; host metadata still exposed. P2/R07. |
| A.8.20, A.8.22 | CC6.6, CC6.7 | Network disabled by server defaults; curl/socket/DNS/PDO gate in code (E06, E09). | Curl/socket denial and server default regressions. | Workspace tests. | P; blanket proof across all extensions/DNS/PDO failure paths absent; opt-in egress is broad. P2/R07. |
| A.8.5, A.8.24 | CC6.1, CC6.7 | Session strict IDs, random generation, locks, persistence and cookie policy (E07). | Session round-trip/strict-ID/concurrency/failure tests; e2e login/CSRF example. | Workspace tests. | P; session payload bounds and native handler locks now have regressions; arbitrary custom storage and residual native limits remain outside this narrow claim. See R04–R05 and R13. |
| A.5.16, A.5.17, A.5.18 | CC6.1–CC6.3 | Application login, permissions, CSRF and credential lifecycle. | Example flow only, not a platform identity service. | No application-specific auth guarantee. | O; application/operator owns authentication and access lifecycle. P1/R11. |
| A.8.6, A.8.26 | CC6.6, CC7.1 | Bounded ingress, body/static/queue/output budgets and cancellation ownership (E03, E08). | `hardening` integration suite; resource-limit e2e; pool test. | Workspace tests. | V for tested caps; P for hard availability isolation. Native operations, estimated memory and disk need OS limits. P1/R04. |
| A.8.6, A.8.28 | CC7.1, CC8.1 | Decompression stops after cap + 1; caller limits are clamped to remaining-memory share and a fixed ceiling (E09). | Counting reader and PHP gzip/deflate/zlib limit tests. | Workspace tests. | V for tested decompression paths; new image/YAML/XML guards reduce allocation/recursion risks; decoder scratch and scanner/platform assurance remain R13; YAML input/events/alias copies and image metadata/output now have additional guards. P1. |
| A.8.6, A.8.28 | CC7.1, CC8.1 | Deserializer checks existing native stack budget before recursion (E08). | Deep payload rejected with headroom; ordinary serialization cases. | Workspace tests. | V for guarded decoder; platform/allocator isolation unproven. P1/R01 corrected. |
| A.8.26, A.8.28 | CC6.6, CC7.1 | XML backend upgraded to patched quick-xml; input/depth/DTD/attribute rejection (E09). | XML security unit tests; dependency audit. | Workspace tests, audit/deny. | V for enumerated cases after local checks; mutable DOM trees and other new extensions require further review. P1/R10. |
| A.8.12, A.8.15 | CC6.7, CC7.2 | Generic server failure responses; display_errors off, generated request IDs, bounded trusted IDs (E08). | `failures_are_contained_per_request`, request-ID/proxy cases. | Workspace tests. | P; application diagnostics and stderr may disclose secrets. Retention/redaction operated externally. P2/R09. |
| A.8.15, A.8.16 | CC4.1, CC7.2, CC7.3 | Aggregate metrics and optional completion logs; no user/session metric labels (E08). | Metrics assertions in e2e. | Workspace tests. | P; alerts, access controls at proxy and response evidence absent. P1/R09. |
| A.8.8, A.5.7 | CC7.1, CC9.2 | Locked graph scanned against RustSec; weekly/manual CI refresh added (E10). | cargo-audit 0.22.2, cargo-deny 0.20.2. | Dependency job fails on vulnerabilities. | P; deprecated YAML backend replaced; both dependency graphs and new-extension changes require fresh review. P1/R10. |
| A.5.19, A.5.21, A.8.19 | CC6.8, CC9.2 | Dependency source allowlist, wildcard prohibition and explicit licenses (E10). | cargo-deny sources/bans/licenses. | Dependency job. | V for policy execution; U for package provenance review. Scanner does not establish dependency authorship. P2/R08. |
| A.5.32, A.8.30 | CC8.1, CC9.2 | License policy and reviewed BSL-1.0 addition for xxhash-rust (E10). | cargo-deny license inventory. | Dependency job. | P; redistribution notices and legal obligations require release review. P2/R08. |
| A.8.4, A.8.9 | CC6.1, CC8.1 | CI uses read-only token and immutable action/container references (E11). | Workflow inspection; lint and shell syntax checks where available. | In configuration. | U; hosted permissions, branch protection and approval settings not inspected. P1/R09. |
| A.8.12, A.8.29 | CC6.7, CC7.1 | Redacted history secret scanning configured (E11). | Pinned gitleaks container. | Separate secret job. | Local history/working-file scans are recorded in follow-up verification; hosted enforcement remains U; a clean scan never proves absence of all secrets. P1/R09. |
| A.8.29 | CC4.1, CC7.1, CC8.1 | Format, clippy, tests, live PHP reference and locked release build (E11). | Commands in evidence index; no weakened lints. | Minimum and stable lanes. | P; concurrent compatibility edits can fail gates; only recorded checks may be called passed. P1/R10, R14. |
| A.8.29 | CC7.1, CC8.1 | Bounded mutation fuzz smoke for PHP parser, FastCGI and paths (E12). | Deterministic loops in ordinary tests. | Workspace test job, job timeout. | P; guided ASan targets now cover syntax, parameters and fixed native adapters; sustained coverage baseline, multipart and protocol framing remain open. P2/R06. |
| A.8.31, A.8.33 | CC6.7, CC8.1 | Disposable test directories and PostgreSQL/TLS harness; no live databases required (E09). | Unit tempdirs; `scripts/test-postgres.sh`. | Dedicated PostgreSQL job. | P; live TLS/cancellation results are recorded in follow-up verification; real data handling owned externally. P1/R09. |
| A.8.32, A.5.37 | CC8.1 | Append-only progress and roadmap; changes linked to reproducible checks (E13). | Diff review; progress naming/frontmatter inspection. | No automatic immutability enforcement. | P; independent approval and signed-change verification required at release. P1/R09. |
| A.8.29 | CC7.1 | Compiler/clippy provide general static checks; no dedicated security dataflow/SAST campaign was established. | No dedicated security SAST result. | No separate SAST job. | N for dedicated security SAST; assess a Rust-capable tool against concrete risks without equating lint success to a security audit. P2/R06. |
| A.8.24, A.8.32 | CC6.8, CC8.1 | Release build documented, lockfile and toolchain pinned (E11, E14). | Locked release compilation; package verification procedure. | Build only; manual attestation configuration exists, without hosted results. | P; local signed-manifest/SPDX tooling exists; no published or hosted provenance established. P2/R08. |
| A.5.21, A.8.24, A.8.32 | CC6.8, CC8.1 | Published artifact SBOM, signature and build provenance were not established. | No consumer verification evidence. | Manual main-only attestation workflow added; not exercised remotely. | P: local resolved SPDX/checksum/signature bundle exists; hosted provenance and consumer flow remain unverified. P2/R08. |
| A.5.24–A.5.28 | CC7.3–CC7.5 | Public reporting and maintainer response responsibilities documented (E14). | Documentation review only. | No response automation evidence. | P for public procedure; O for assigned on-call, incident evidence and exercises. P1/R09, R11. |

## Organisational boundary and applicability

| ISO identifier(s) / area | SOC Security criteria | Status and required external evidence |
|---|---|---|
| Clauses 4–10: scope, leadership, risk treatment, resources, assessment and improvement | CC1.1–CC1.5, CC2.1–CC2.3, CC3.1–CC3.4, CC4.1–CC4.2, CC5.1–CC5.3 | O: accountable management, defined system/service, risk register and treatment, SoA, internal audit, management review, corrective actions; a repository policy is insufficient. |
| A.5.1–A.5.6, A.5.9, A.5.10 | CC1, CC2, CC5 | O: approved policies, roles, inventories, acceptable use, oversight and relevant contacts. |
| A.6.1–A.6.8 | CC1.4, CC1.5, CC2.2, CC6.2 | O: personnel screening as appropriate, training, employment changes, confidentiality, remote work and reporting records. |
| A.7.1–A.7.14 | CC6.4, CC6.5 | O: physical/environmental safeguards and asset disposal for hosting/development endpoints; no physical implementation belongs in the runtime. |
| A.5.15–A.5.18, A.8.1, A.8.2, A.8.18 | CC6.1–CC6.3 | O: privileged access, endpoint security, joiner/mover/leaver controls, MFA, access review and emergency access. |
| A.5.19–A.5.23 | CC9.2 | O: supplier selection, contracts, cloud responsibility, ongoing supplier review; dependency scans are only product evidence. |
| A.5.29, A.5.30, A.8.13, A.8.14 | CC9.1; Security relevance only | O: continuity, restoration exercises and redundancy; runtime limits do not prove continuity. No claim about SOC Availability criteria. |
| A.5.31, A.5.33–A.5.36, A.8.10 | CC2, CC5, CC6.5 | O: legal obligations, record protection, privacy, retention/deletion and independent review. Scope depends on actual data and service. |
| A.8.11, A.8.23 | CC6.7 | NA for core runtime: no managed dataset masking or employee web-browsing service. May apply to operator or applications; do not carry this exclusion into an organisational SoA automatically. |

SOC Security requires the common-criteria control environment, communication, risk,
monitoring, control activities, logical/physical access, operations, change and risk
mitigation context. Code tests primarily contribute to CC6–CC8; they cannot substitute
for CC1–CC5 or CC9 organisational evidence or a Type II operating period.


## Follow-up claim validation

The [follow-up record](followup.md) binds each claimed correction to named tests and
source snapshots. R04/R05 are closed only for the bounded native storage/lock paths;
R13 remains a release blocker. New fuzz and release workflows are configured controls,
not hosted operational evidence. A local signed manifest proves integrity under an
explicit verification key, not organisational approval or independent reproducibility.
The SPDX document inventories a target-filtered resolved Cargo graph, including build/dev
dependencies; it does not assert exact linked contents or complete native provenance.
