#!/usr/bin/env python3
"""Check public hosted-only workflow policy offline or aggregate Actions job results."""
import argparse
import json
import os
from pathlib import Path

WORKFLOWS = Path(__file__).resolve().parents[1] / ".github" / "workflows"
HOSTED = "ubuntu-24.04"
HOSTED_RELEASE = "ubuntu-latest"
FAMILIES = ("rust", "postgres", "mysql", "dependencies", "secrets")


def check_results(results):
    if set(results) != set(FAMILIES):
        raise ValueError(f"Incomplete or unexpected job families: {sorted(results)}")
    failed = [name for name, row in results.items() if row.get("result") != "success"]
    if failed:
        raise ValueError(f"Required jobs did not pass: {failed}")


def check_jobs(jobs, names, expected_runner=HOSTED):
    expected = set(names)
    if set(jobs) != expected:
        raise ValueError(f"Unexpected or missing jobs: {set(jobs) ^ expected}")
    for name in names:
        job = jobs[name]
        runner = job.get("runs-on")
        if runner != expected_runner:
            raise ValueError(f"Unexpected runner on {name}: {runner!r} (expected {expected_runner!r})")
        if name == "required":
            if set(job.get("needs", [])) != set(FAMILIES):
                raise ValueError(f"Incomplete requirements on {name}")
            if job.get("if") != "always()":
                raise ValueError(f"Unexpected condition on {name}: {job.get('if')!r}")


def check_policy():
    import yaml  # Only the offline review needs PyYAML. The summary uses the stdlib.

    for workflow, names, runner in (
        ("ci", (*FAMILIES, "required"), HOSTED),
        ("application-acceptance", ("wordpress", "drupal"), HOSTED),
        ("fuzz", ("fuzz",), HOSTED),
        ("ndx-standalone", ("ndx_standalone",), HOSTED),
        ("release-evidence", ("evidence",), HOSTED_RELEASE),
    ):
        jobs = yaml.safe_load((WORKFLOWS / f"{workflow}.yml").read_text())["jobs"]
        check_jobs(jobs, names, expected_runner=runner)
        if workflow == "ci":
            for job, matrix in (
                ("rust", {"toolchain": ["1.89.0", "stable"]}),
                ("mysql", {"image": ["mariadb:11.4", "mysql:8.4"]}),
            ):
                if jobs[job]["strategy"]["matrix"] != matrix:
                    raise ValueError(f"Missing or changed {job} matrix")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("policy", "results"))
    try:
        if parser.parse_args().mode == "policy":
            check_policy()
        else:
            check_results(json.loads(os.environ["PHC_RESULTS"]))
    except (ValueError, KeyError) as error:
        parser.error(str(error))
    print("CI checks passed")
