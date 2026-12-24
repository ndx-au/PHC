"""P04 soak qualification controls without a dedicated machine."""

from collections import Counter
from pathlib import Path
import subprocess
import sys
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
import benchmark


class SoakTests(unittest.TestCase):
    def test_abbreviated_qualification_is_rejected_before_startup(self):
        for option, value in (('--warmup-seconds', '299'), ('--soak-seconds', '1799'),
                              ('--runs', '2'), ('--workers', '3'), ('--concurrency', '3'),
                              ('--build-profile', 'debug')):
            with self.subTest(option=option):
                result = subprocess.run([
                    sys.executable, SCRIPTS / 'benchmark.py', '--qualify-soak',
                    '--supervised-cgroup', '/unused', '--output', 'unused.json',
                    '--soak-seconds', '1800', '--runs', '3', option, value,
                ], capture_output=True, text=True)
                self.assertEqual(result.returncode, 2)
                self.assertIn('qualification requires', result.stderr)

    def test_interval_tails_and_missing_data(self):
        summary = benchmark.latency_summary(Counter({20: 50, 200: 45, 201: 5}), 2)
        self.assertEqual(summary, dict(requests=100, requests_per_second=50,
                                      p50_ms=2, p95_ms=20, p99_ms=20.1))
        with self.assertRaises(RuntimeError):
            benchmark.latency_summary(Counter(), 60)

    def test_all_repetitions_and_both_workload_types_are_required(self):
        runs = [dict(dynamic_soak=dict(threshold_failures=[]),
                     results=dict(sqlite=dict(requests_per_second=500, p95_ms=20))) for _ in range(3)]
        self.assertEqual(benchmark.qualification_failures(runs), [])
        runs[1]['dynamic_soak']['threshold_failures'].append('memory growth')
        runs[2]['results']['sqlite']['p95_ms'] = 20.1
        self.assertEqual(benchmark.qualification_failures(runs), [
            'run 2: memory growth', 'run 3: sqlite outside throughput or p95 budget'])
