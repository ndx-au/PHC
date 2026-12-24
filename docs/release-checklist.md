# Release qualification

Record the full candidate commit, artifact digests, environment, UTC dates and
evidence links for each gate. Missing or cancelled jobs leave the gate open.
The [roadmap](../ROADMAP.md) defines who owns each qualification. Results from
a different build are historical evidence.

## Public CI and build review

| Workflow | Runner |
|---|---|
| CI (`ci.yml`) | Ephemeral GitHub-hosted Ubuntu 24.04 |
| Application acceptance (`application-acceptance.yml`) | Ephemeral GitHub-hosted Ubuntu 24.04 |
| Security fuzzing (`fuzz.yml`) | Ephemeral GitHub-hosted Ubuntu 24.04 |
| Standalone NDX integration (`ndx-standalone.yml`) | Ephemeral GitHub-hosted Ubuntu 24.04 |
| Release evidence (`release-evidence.yml`) | Ephemeral GitHub-hosted `ubuntu-latest`, dispatched on `main` |

All public workflows run exclusively on ephemeral GitHub-hosted runners.
Self-hosted runners are rejected by the CI policy checker.

- [ ] Run `python3 scripts/check-ci.py policy` with PyYAML installed and
  `python3 -m unittest discover -s scripts/tests`. Confirm the review rejects
  a self-hosted runner and a missing job in the summary.
- [ ] On one revision, record successful CI links for both Rust toolchains,
  PostgreSQL, MariaDB, MySQL, dependency and history jobs and their aggregate
  result.
- [ ] Confirm formatting, strict lint, builds, tests and CLI capabilities
  for the default and minimal binaries. Retain both digests per toolchain.
  Swapping the binaries must fail `scripts/check-cli-features.sh`.

## P09 external gates

All four gates remain open. P14 success alone cannot qualify a release.

| Gate | Owner | Evidence still required |
|---|---|---|
| R06 | Test maintainer | Sustained GitHub-hosted Linux run on the candidate with protocol coverage including HTTP/2. Record duration and coverage. The short scheduled private main job on shared runners does not qualify. |
| R08 | Release maintainer | Hosted provenance and independent clean rebuild with matching checksums for the same artifact. |
| R09 | Repository administrator | Dated review of effective repository controls and evidence of rejection of a disallowed change. Retain private details outside the source tree. |
| R13 | Runtime maintainer | Native resource assurance under supervised cgroup limits, with measured recovery on the candidate. |

Recheck the dependency maintenance items and all remaining requirements in the
[remediation record](security/remediation.md). Dedicated capacity evidence
(P04) and workload acceptance (P17) remain separate from this checklist.

## P09 dependency maintenance and lint

- [ ] Follow the [lockfile review](dependencies.md#p09-dependency-and-lint-review)
  for R10. Attach the MySQL and PEM maintenance decision and regression results.
- [ ] For R14, match build and strict all-target Clippy results to the same
  candidate and lock digest on the minimum and stable toolchains. Reject
  a control report from a different commit even when its digest matches.
