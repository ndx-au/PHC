import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location("ci", Path(__file__).resolve().parents[1] / "check-ci.py")
ci = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ci)


class CiTest(unittest.TestCase):
    def test_required_summary(self):
        results = {name: {"result": "success"} for name in ci.FAMILIES}
        ci.check_results(results)
        for state in ("skipped", "failure", "cancelled"):
            results["mysql"] = {"result": state}
            with self.assertRaisesRegex(ValueError, "did not pass"):
                ci.check_results(results)
        del results["mysql"]
        with self.assertRaisesRegex(ValueError, "Incomplete"):
            ci.check_results(results)

    def test_reject_self_hosted_and_missing_jobs(self):
        jobs = {
            "rust": {"runs-on": ci.HOSTED, "steps": []},
        }
        ci.check_jobs(jobs, ["rust"])
        jobs["rust"]["runs-on"] = {"group": "self-hosted-pool", "labels": ["self-hosted", "x64"]}
        with self.assertRaisesRegex(ValueError, "Unexpected runner"):
            ci.check_jobs(jobs, ["rust"])
        jobs["rust"]["runs-on"] = "self-hosted"
        with self.assertRaisesRegex(ValueError, "Unexpected runner"):
            ci.check_jobs(jobs, ["rust"])
        with self.assertRaisesRegex(ValueError, "Unexpected or missing jobs"):
            ci.check_jobs(jobs, ["rust", "postgres"])
