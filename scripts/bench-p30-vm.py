#!/usr/bin/env python3
"""Time paired CLI processes on two release binaries. Includes load and compilation."""
import argparse
import os
from pathlib import Path
import runpy
import statistics
import subprocess
import tempfile
import time


def cases(scripts, fixtures):
    cyclic = runpy.run_path(str(scripts / "bench-p28-layouts.py"))["CASES"]["a3_cyclic_gc"][0]
    return {
        "a1_typed_oop": """
class Counter {
    private int $n=1;
    public function step(int $x):int {
        $this->n=($this->n+$x)&65535;
        return $this->n;
    }
    public function run(int $limit):int {
        $sum=0;
        for($i=0;$i<$limit;$i++) $sum+=$this->step($i);
        return $sum;
    }
}
$c=new Counter; echo $c->run(200000);
""",
        "a1_untyped": """
$s=0;for($i=0;$i<200000;$i++) $s=($s+($i*3))^($i>>1);echo $s;
""",
        "a2_cow_array": fixtures["WORKLOADS"]["a2_cow_array"],
        "a3_cyclic_gc": cyclic,
        "c1_json": fixtures["WORKLOADS"]["c1_json"],
        "b1_autoload": fixtures["AUTOLOAD"],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--pairs", type=int, default=11)
    args = parser.parse_args()
    binaries = [args.before.resolve(), args.after.resolve()]
    scripts = Path(__file__).parent
    fixtures = runpy.run_path(str(scripts / "bench-p27-sso.py"))
    workloads = cases(scripts, fixtures)
    env = dict(os.environ)
    env.pop("PHC_DISABLE_SPECIALIZATION", None)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        fixtures["fixtures"](root)
        for name, body in workloads.items():
            path = root / f"{name}.php"
            path.write_text("<?php\n" + body)
            samples = [[], []]
            expected = None
            for pair in range(args.pairs + 1):
                for index in (pair % 2, 1 - pair % 2):
                    start = time.perf_counter_ns()
                    result = subprocess.run([binaries[index], "run", path], cwd=root, env=env,
                                            capture_output=True, check=True, timeout=60)
                    elapsed = (time.perf_counter_ns() - start) / 1e6
                    if expected is None:
                        expected = result.stdout
                    if not expected or expected != result.stdout or result.stderr:
                        raise RuntimeError((name, expected, result))
                    if pair:
                        samples[index].append(elapsed)
            before, after = map(statistics.median, samples)
            print(name, f"{before:.3f} {after:.3f} {after / before - 1:+.1%}", expected, flush=True)


if __name__ == "__main__":
    main()
