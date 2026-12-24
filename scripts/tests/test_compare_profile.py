import copy
from pathlib import Path
import runpy
import unittest

comparison = runpy.run_path(str(Path(__file__).resolve().parents[1] / "compare-profile.py"))


class ComparisonTest(unittest.TestCase):
    def setUp(self):
        self.plan = dict(smoke=False, config={"supervised": False}, artifacts={"phc": "a" * 64, "fpm": "b" * 64},
                         limits=dict(min_rps=1, max_p95_ms=20, max_p99_ms=30,
                                     max_recovery_ms=300, max_rss_mib_per_min=1))
        self.rows = [dict(role=role, repetition=index, plan=comparison["fingerprint"](self.plan),
                          digest=digest, warmup_secs=300, measured_secs=1800, requests=1800,
                          p95_ms=15, p99_ms=30, recovery_ms=110, rss_mib_per_min=0.8,
                          stages=dict(peak_sampled_busy=1, mean_execution_ms=5, mean_queue_ms=1,
                                      worker_replacements=None) if role == "phc" else None)
                     for role, digest in self.plan["artifacts"].items() for index in (1, 2, 3)]

    def test_repetitions(self):
        comparison["validate"](self.plan, self.rows)
        for data in (self.rows[:-1], self.rows[:-1] + self.rows[:1]):
            with self.assertRaisesRegex(ValueError, "repetition"):
                comparison["validate"](self.plan, data)

    def test_incomplete_or_unmatched_data(self):
        for key, value in (("digest", "0" * 64), ("warmup_secs", 299),
                           ("measured_secs", 1799), ("requests", 1799), ("p95_ms", 21),
                           ("p99_ms", 30.01), ("rss_mib_per_min", 1.1), ("recovery_ms", 301)):
            with self.subTest(key=key), self.assertRaises(ValueError):
                changed = copy.deepcopy(self.rows)
                changed[0][key] = value
                comparison["validate"](self.plan, changed)
        self.plan["limits"]["min_rps"] = .1
        with self.assertRaisesRegex(ValueError, "digest"):
            comparison["validate"](self.plan, self.rows)

    def test_stages_exclude_warmup(self):
        def counters(count):
            return {f'phc_stage_seconds_{field}{{stage="{stage}"}}': count * scale
                    for field, scale in (("count", 1), ("sum", .001))
                    for stage in ("queue", "execution")}
        stages = comparison["stages"](counters(20), counters(120), 100, [0, 1])
        self.assertIsNone(stages["worker_replacements"])
        key = 'phc_supervised_worker_replacements_total{slot="0"}'
        measured = comparison["stages"]({**counters(20), key: 5}, {**counters(120), key: 7}, 100, [1])
        self.assertEqual(measured["worker_replacements"], 2)
        self.assertAlmostEqual(stages["mean_execution_ms"], 1)
        self.assertEqual(stages["peak_sampled_busy"], 1)
        with self.assertRaisesRegex(ValueError, "boundary"):
            comparison["stages"](counters(20), counters(120), 120, [1])
