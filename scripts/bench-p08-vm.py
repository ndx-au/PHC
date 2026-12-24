#!/usr/bin/env python3
"""Reproducible P08 execution engine microbenchmark harness.

Compares PHC (`phc -r` / `phc run`) against PHP 8.4 on the same host across
AST-heavy loops, hot function calls, and reference-active local reads.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

WORKLOADS: dict[str, tuple[str, str]] = {
    "int_loop": (
        "<?php\n"
        "$s = 0;\n"
        "for ($i = 0; $i < 200000; $i++) {\n"
        "    $s = ($s + ($i * 3)) ^ ($i >> 1);\n"
        "}\n"
        "echo $s;\n",
        "Tight 200k integer arithmetic/bitwise for-loop",
    ),
    "fn_call_loop": (
        "<?php\n"
        "function step($x, $y) {\n"
        "    return (($x + $y) * 2) - ($x & 7);\n"
        "}\n"
        "$s = 1;\n"
        "for ($i = 0; $i < 100000; $i++) {\n"
        "    $s = step($s & 65535, $i);\n"
        "}\n"
        "echo $s;\n",
        "100k hot user-function calls with arithmetic",
    ),
    "fib_iter": (
        "<?php\n"
        "function fib($n) {\n"
        "    $a = 0;\n"
        "    $b = 1;\n"
        "    for ($i = 0; $i < $n; $i++) {\n"
        "        $t = $a + $b;\n"
        "        $a = $b;\n"
        "        $b = $t;\n"
        "    }\n"
        "    return $a;\n"
        "}\n"
        "$sum = 0;\n"
        "for ($k = 0; $k < 5000; $k++) {\n"
        "    $sum += fib(30);\n"
        "}\n"
        "echo $sum;\n",
        "5k calls to iterative fib(30)",
    ),
    "ref_snapshot_hot": (
        "<?php\n"
        "$arr = [10, 20, 30];\n"
        "$ref = &$arr[0];\n"
        "$ref = 11;\n"
        "$acc = 0;\n"
        "for ($i = 0; $i < 100000; $i++) {\n"
        "    $acc += $i + $arr[0];\n"
        "}\n"
        "echo $acc;\n",
        "100k loop with active container reference (reference_snapshot hotspot)",
    ),
}


def run_timed(cmd: list[str], runs: int) -> tuple[float, str]:
    # Warmup
    warm = subprocess.run(cmd, capture_output=True, text=True, check=True)
    out = warm.stdout.strip()
    times_ms: list[float] = []
    for _ in range(runs):
        t0 = time.perf_counter()
        res = subprocess.run(cmd, capture_output=True, text=True, check=True)
        dt_ms = (time.perf_counter() - t0) * 1000.0
        if res.stdout.strip() != out:
            raise RuntimeError(
                f"Non-deterministic output for {cmd}: {res.stdout.strip()!r} != {out!r}"
            )
        times_ms.append(dt_ms)
    return statistics.median(times_ms), out


def main() -> int:
    parser = argparse.ArgumentParser(description="P08 execution engine microbenchmark")
    parser.add_argument(
        "--phc",
        default="/mnt/build/phc-target/release/phc",
        help="Path to release phc binary",
    )
    parser.add_argument(
        "--php",
        default=shutil.which("php") or "",
        help="Path to PHP 8.4 binary (optional)",
    )
    parser.add_argument("--runs", type=int, default=5, help="Timed runs per workload")
    parser.add_argument("--json", action="store_true", help="Emit JSON output")
    args = parser.parse_args()

    phc_bin = Path(args.phc)
    if not phc_bin.is_file():
        raise SystemExit(f"phc binary not found: {phc_bin}")

    php_bin = Path(args.php) if args.php else None
    if php_bin and not php_bin.is_file():
        php_bin = None

    results: dict[str, dict[str, object]] = {}
    with tempfile.TemporaryDirectory(prefix="phc-p08-bench-") as tmpdir:
        for name, (code, desc) in WORKLOADS.items():
            script = Path(tmpdir) / f"{name}.php"
            script.write_text(code, encoding="utf-8")

            phc_ms, phc_out = run_timed([str(phc_bin), "run", str(script)], args.runs)
            entry: dict[str, object] = {
                "description": desc,
                "phc_ms": round(phc_ms, 2),
                "output": phc_out,
            }
            if php_bin:
                php_ms, php_out = run_timed([str(php_bin), str(script)], args.runs)
                if php_out != phc_out:
                    raise RuntimeError(
                        f"Output mismatch on {name}: phc={phc_out!r} vs php={php_out!r}"
                    )
                entry["php_ms"] = round(php_ms, 2)
                entry["ratio_vs_php"] = round(phc_ms / php_ms, 2) if php_ms > 0 else None
            results[name] = entry

    if args.json:
        print(json.dumps(results, indent=2))
    else:
        print(f"{'Workload':<18} {'PHC (ms)':>10} {'PHP 8.4 (ms)':>13} {'Ratio':>8}  Output")
        print("-" * 70)
        for name, data in results.items():
            php_str = f"{data['php_ms']:>13.2f}" if "php_ms" in data else f"{'n/a':>13}"
            ratio_str = (
                f"{data['ratio_vs_php']:>7.2f}x"
                if data.get("ratio_vs_php") is not None
                else f"{'n/a':>8}"
            )
            print(
                f"{name:<18} {data['phc_ms']:>10.2f} {php_str} {ratio_str}  {data['output']}"
            )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
