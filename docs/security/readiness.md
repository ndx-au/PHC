# PHC security readiness assessment

2026-10-25 · Product engineering assessment of the inspected working tree.

## Executive summary

PHC has a substantive experimental security baseline: safe-Rust workspace enforcement,
request-local state, dedicated PHP threads, capability filesystem access, restrictive
server defaults, document-root routing, bounded ingress and execution budgets, session
persistence safeguards, and configured dependency/secret CI gates. It remains unsuitable
as a hostile multi-tenant execution service. Memory safety does not establish application
logic correctness, sandbox completeness or hard resource isolation.

This review corrected five classes of weakness: missing deserializer stack-budget
checks, a host USER environment-policy bypass, malformed/ambiguous FastCGI parameter and
request sequencing, vulnerable XML dependency/input handling, and decompression that
allocated expanded output before applying its limit. Corrections include targeted tests.
Weekly/manual CI refresh and bounded deterministic mutation fuzz smoke were added.

The follow-up adds bounded session reads/writes and native handler locking, image
pre-allocation checks, bounded YAML value construction/emission and XML tree-copy limits.
The principal remaining technical risk is native resource assurance (R13): decoder scratch
allocation limits are best-effort and the YAML backend buffers events before the bounded
visitor. Native operations can exceed cooperative deadlines, and network opt-in remains
broad. Local release inventory/signature tooling and a hosted attestation workflow exist;
hosted enforcement, published provenance and independent reproducibility are unverified. Do not make production security claims while these P1 risks lack a correction
or accountable risk acceptance and deployment restrictions.

## Scope and method

Read repository instructions, roadmap, security/operations/dependency documentation,
workflow configuration, manifests/lockfile, architecture, source and tests across all six
crates. Trace server admission → routing/body parsing → dedicated execution → filesystem,
environment, networking, session and database interfaces; inspect new native parser/media
extensions and supply-chain gates. Run independent checks in an isolated build directory.
See [evidence and reproduction](evidence.md) and [dated verification](verification.md).

The starting tree contained substantial concurrent compatibility changes. This assessment
covers that working tree plus these incremental security edits, not only committed HEAD.
It is a source review and regression-based assessment, not an exhaustive penetration test,
cryptographic review, platform certification, or proof of deployment safety. It does not
adopt the user's separate background regression results. Remote hosting settings, private
reporting availability and real operational controls were not inspected.

## Prioritised implementation plan and disposition

1. **P1: close locally demonstrable boundary/resource defects.** Implemented FastCGI
   fail-closed decoding/sequencing, policy-aware runtime user information, native decoder
   stack guard, patched XML dependency with bounded parsing, and bounded decompression.
   Regression names and results are linked in the evidence index.
2. **P1: establish honest evidence and expose remaining blockers.** Created source-linked
   architecture/threat model, product control matrix, remediation register and verification
   record. Preserve existing strict gates; record failures rather than waive them.
3. **P2: make assurance repeatable.** Added local check/evidence commands, weekly/manual
   CI and deterministic mutation smoke without new fuzz dependencies or runner privileges.
   Coverage-guided campaigns remain a separate improvement with explicit resource budgets.
4. **P1/P2: complete the next hardening and operational tranche.** Session/media/YAML/DOM
   limits, handler concurrency, hosted gates/reporting, release inventory and provenance
   remain open with proposed owners and acceptance criteria in the register.

## Verified repository controls

The [control map](controls.md) marks narrow verified claims separately from partial or
unverified controls. Passing local tests demonstrate the enumerated cases for document-root
routing, capability confinement, environment access policy, session behaviour, resource
admission/cancellation, stack-budget decoding, XML parsing, decompression and mutations.
Fresh dependency checks show the corrected lockfile passes advisory/source/license policy,
with a YAML maintenance warning retained. See verification for exact scope, failures and
checks not executed. Workflow definitions alone are never treated as hosted run evidence.

Architectural protections were preserved: no project unsafe code added, PHP remains on
dedicated threads, server network/environment defaults remain denied, filesystem roots
remain constrained, and FastCGI does not trust SCRIPT_FILENAME. CLI/library policy defaults
are intentionally broader and are explicitly documented.

## Outstanding gaps and remediation register

The [prioritised register](remediation.md) records severity, boundary, suggested owner,
action and verification for R01–R14. Major remaining gaps:

- **P1 product blocker:** residual native media/YAML resource assurance (R13), including
  decoder scratch allocation and parser event buffering. Confirm strict gates on the final
  reviewed revision; session storage/handler fixes are scoped corrections, not guarantees
  about arbitrary application callbacks.
- **P1 organisational:** assign risk/incident/release ownership, verify repository access,
  protected branches/required reviews/checks, reporting channel and evidence retention.
- **P2:** sustained guided campaigns, coverage baseline and more protocol-state targets;
  reviewed YAML backend maintenance strategy. The new local SPDX/checksum/signature tools
  and manual attestation workflow need protected hosted execution and consumer evidence.
- **Deployment restriction:** trusted applications only, unprivileged OS identity, immutable
  code/private state, TLS proxy and egress/resource/supervisor limits. These are operator
  requirements, not safeguards automatically enforced by the repository.

## ISO 27001 / 27002 mapping

[Engineering crosswalk](controls.md) maps relevant Annex A identifiers to actual PHC
source, automated checks, configured CI, status and gaps. Stronger repository evidence
concerns engineering and technology controls in A.8, plus dependencies, response procedures
and evidence practices in A.5. Applicability and risk treatment must be decided within the
organisation's ISMS. No complete Annex A applicability determination is claimed.

ISO/IEC 27001 clauses 4–10 need organisational scope, leadership, resources, risk assessment,
treatment/SoA, operational records, internal audit, management review and improvement.
These remain outside this public product repository. ISO/IEC 27002 supplies guidance;
this review creates neither a certification nor a claim of conformance.

## SOC 2 Security mapping

Tests/configuration primarily contribute evidence relevant to CC6 access/boundaries,
CC7 security operations and CC8 change management. The map includes CC1–CC5 governance,
communication, risk, monitoring and control activities, plus CC9 mitigation/suppliers as
organisational dependencies. Product evidence does not establish the full criteria or a
Type II operating period. No claim is made for Availability, Confidentiality, Processing
Integrity or Privacy categories.

## Audit evidence index and next review

Start with [evidence.md](evidence.md), [verification.md](verification.md),
[engineering procedures](development.md), [SECURITY.md](../../SECURITY.md),
[CI](../../.github/workflows/ci.yml) and the appended Dot Progress record.
Local bundle/signature verification and the manual release workflow are described in
[evidence.md](evidence.md). No published release or hosted attestation was established.
Before external assessment, bind evidence to an immutable reviewed revision and preserve
sanitised execution records, reviewer decisions and hosted run/artifact identities.

Review this assessment after any new native/host I/O extension, parser/protocol change,
limits/defaults change, dependency advisory or release. A maintainer must revalidate
claims against the then-current working tree and deployment model.

## Certification boundary

PHC can demonstrate specific engineering practices and reproducible behaviour in tested
conditions. NDX must separately establish the appropriately scoped organisation/service,
ISMS and operational controls, risk ownership, people/access/supplier controls, incident
and continuity capabilities, evidence retention and operating effectiveness. Independent
certification or attestation requires the appropriate qualified assessor.

**Neither PHC nor NDX is represented by this assessment as ISO 27001 certified or SOC 2
attested. Repository evidence alone does not demonstrate organisation-wide compliance.**


## Remediation follow-up

This continues the original assessment. See [follow-up results](followup.md) and the latest
section of [verification.md](verification.md) for executed checks, ignored-test prerequisites,
individual lint exceptions, exact changed files and commit readiness. The earlier baseline
results remain historical; they are not substituted for follow-up verification.
