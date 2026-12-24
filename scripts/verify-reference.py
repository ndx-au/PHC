#!/usr/bin/env python3
"""Read-only verification of checked-in oracles against PHP 8.4; never rewrites them."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--require-prerequisites', action='store_true')
args = parser.parse_args()
version = subprocess.check_output(['php', '-r', 'echo PHP_MAJOR_VERSION,".",PHP_MINOR_VERSION;'], timeout=5)
if version != b'8.4':
    raise SystemExit('Reference verification requires PHP 8.4')
passed = skipped = 0
for script in sorted(Path('tests/compat').resolve().glob('*.php')):
    required = script.with_suffix('.requires')
    missing = []
    if required.exists():
        missing = [k.strip() for k in required.read_text().splitlines() if k.strip() and not k.startswith('#') and not os.environ.get(k.strip())]
    if missing:
        if args.require_prerequisites:
            raise SystemExit(f'{script.name}: missing required fixture environment')
        skipped += 1
        print(f'SKIP {script.name}: missing prerequisites')
        continue
    expected = script.with_suffix('.expected').read_bytes()
    exit_file = script.with_suffix('.exit')
    expected_exit = int(exit_file.read_text().strip()) if exit_file.exists() else 0
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        result = subprocess.run(['php', '-d', 'memory_limit=64M', '-d', 'max_execution_time=10', '-d', 'display_errors=0', '-d', 'log_errors=1', '-d', 'error_log=', '-d', 'html_errors=0', str(script)], cwd=script.parent, stdout=out, stderr=err, timeout=15)
        if out.tell() > 64 * 1024 * 1024 or err.tell() > 1024 * 1024:
            raise SystemExit(f'{script.name}: reference output exceeded budget')
        out.seek(0)
        if result.returncode != expected_exit or out.read() != expected:
            raise SystemExit(f'{script.name}: PHP output/exit disagrees with checked-in oracle')
        err.seek(0)
        diagnostics = err.read().replace(str(script).encode(), b'<fixture>')
        # Match PHC compat-test normalisation: PHP prints `Warning:  msg`.
        for label in (b'Warning', b'Notice', b'Deprecated', b'Fatal error', b'Parse error'):
            diagnostics = diagnostics.replace(label + b':  ', label + b': ')
        stderr_oracle = script.with_suffix('.stderr')
        # Match PHC compat-test: non-zero exits without a .stderr oracle skip diagnostic equality.
        if not stderr_oracle.exists():
            if expected_exit == 0 and diagnostics:
                raise SystemExit(f'{script.name}: PHP diagnostics disagree with checked-in oracle')
        else:
            expected_stderr = stderr_oracle.read_bytes()
            for label in (b'Warning', b'Notice', b'Deprecated', b'Fatal error', b'Parse error'):
                expected_stderr = expected_stderr.replace(label + b':  ', label + b': ')
            if diagnostics != expected_stderr:
                raise SystemExit(f'{script.name}: PHP diagnostics disagree with checked-in oracle')
    passed += 1
    print(f'PASS {script.name}')
if not passed:
    raise SystemExit('No reference fixtures verified')
print(f'{passed} reference fixtures passed; {skipped} skipped')
