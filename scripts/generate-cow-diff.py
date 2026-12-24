#!/usr/bin/env python3
"""Bounded CoW/reference differential generator.

Builds a small random suite of array/object reference cases, compares
`phc run` against PHP 8.4, and writes failing seeds under scratch/ for
minimisation into reviewed fixtures. Does not rewrite checked-in oracles.
"""
from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path
import random
import subprocess
import sys
import tempfile

REPO = Path(__file__).resolve().parent.parent
CASES = [
    # CoW share without PHP refs → two array copies on the wire.
    """$a=[1,2]; $x=[$a,$a]; echo serialize($x), "\\n";""",
    # Object identity keeps r:n.
    """$o=new stdClass; $o->v=1; $x=[$o,$o]; echo serialize($x), "\\n";""",
    # Real refs use R:n.
    """$a=[1]; $x=[&$a,&$a]; echo serialize($x), "\\n"; $x[0][0]=9; echo $x[1][0], "\\n";""",
    # Nested CoW then mutate one branch.
    """$a=['k'=>1]; $b=$a; $b['k']=2; echo $a['k'], ',', $b['k'], "\\n";""",
    # Foreach by-value leaves source intact.
    """$a=[1,2]; foreach ($a as $v) { $v++; } echo implode(',', $a), "\\n";""",
    # Foreach by-ref mutates.
    """$a=[1,2]; foreach ($a as &$v) { $v++; } unset($v); echo implode(',', $a), "\\n";""",
]


def run(binary: Path, source: str, cwd: Path) -> tuple[int, str, str]:
    script = cwd / 'case.php'
    script.write_text('<?php\n' + source + '\n')
    env = os.environ.copy()
    completed = subprocess.run(
        [str(binary), str(script)] if binary.name == 'php' or 'php' in str(binary)
        else [str(binary), 'run', str(script)],
        cwd=cwd,
        capture_output=True,
        text=True,
        timeout=20,
    )
    return completed.returncode, completed.stdout, completed.stderr


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--seed', type=int, default=None)
    parser.add_argument('--cases', type=int, default=24)
    parser.add_argument('--phc', type=Path, default=REPO / 'target/release/phc')
    parser.add_argument('--php', type=Path, default=Path('php'))
    parser.add_argument('--out', type=Path, default=REPO / 'scratch' / 'cow-diff')
    args = parser.parse_args()
    seed = args.seed if args.seed is not None else random.randrange(1 << 31)
    rng = random.Random(seed)
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / 'seed.txt').write_text(str(seed) + '\n')
    failures = 0
    for i in range(args.cases):
        source = rng.choice(CASES)
        # Light mutation: shuffle literals.
        if rng.random() < 0.5:
            source = source.replace('[1,2]', f'[{rng.randint(0,9)},{rng.randint(0,9)}]')
        with tempfile.TemporaryDirectory(prefix='cow-php-') as php_dir, tempfile.TemporaryDirectory(prefix='cow-phc-') as phc_dir:
            php_rc, php_out, php_err = run(args.php, source, Path(php_dir))
            phc_rc, phc_out, phc_err = run(args.phc, source, Path(phc_dir))
        digest = hashlib.sha256(source.encode()).hexdigest()[:12]
        if php_rc != phc_rc or php_out != phc_out:
            failures += 1
            case_dir = args.out / f'fail-{digest}'
            case_dir.mkdir(exist_ok=True)
            (case_dir / 'case.php').write_text('<?php\n' + source + '\n')
            (case_dir / 'php.out').write_text(php_out)
            (case_dir / 'phc.out').write_text(phc_out)
            (case_dir / 'meta.txt').write_text(f'seed={seed}\nphp_rc={php_rc}\nphc_rc={phc_rc}\nphp_err={php_err!r}\nphc_err={phc_err!r}\n')
            print(f'FAIL {digest}')
        else:
            print(f'PASS {digest}')
    print(f'seed={seed}; failures={failures}/{args.cases}')
    return 1 if failures else 0


if __name__ == '__main__':
    sys.exit(main())
