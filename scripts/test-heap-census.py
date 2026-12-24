#!/usr/bin/env python3
"""Measure the read-only CLI heap census on fixed retained and discarded graphs."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

from validation_evidence import Evidence, process_cgroup


def cases(binary, evidence):
    with binary.open('rb') as artifact:
        evidence.mark('artifact', sha256=hashlib.file_digest(artifact, 'sha256').hexdigest())
    samples = [
        ('discarded', 20_000, False, 64, False, 0),
        ('retained', 10_000, True, 64, False, 0),
        ('discarded_under_16m', 20_000, False, 16, False, 255),
        ('reclaimed_under_64m', 20_000, False, 64, True, 0),
        ('reclaimed_under_16m', 20_000, False, 16, True, 0),
        ('retained_under_16m', 20_000, True, 16, True, 255),
    ]
    for name, count, retain, limit, reclaim, expected_exit in samples:
        keep = '$retained[] = $node;' if retain else ''
        code = f"""
$live = new stdClass;
$retained = [];
for ($i = 0; $i < {count}; ++$i) {{
    $node = new stdClass;
    $node->cycle = $node;
    $node->payload = str_repeat('x', 1024);
    {keep}
    unset($node);
}}
echo 'done';
"""
        evidence.mark('case_start', case=name, memory_mib=limit, iterations=count)
        flags = ['--experimental-plain-object-gc'] if reclaim else []
        start = time.monotonic()
        with tempfile.TemporaryFile() as output, tempfile.TemporaryFile() as errors:
            child = subprocess.Popen([
                binary, 'run', '--heap-report', *flags, '--memory-mb', str(limit),
                '--timeout', '25', '-r', code,
            ], stdout=output, stderr=errors)
            _, status, usage = os.wait4(child.pid, 0)
            child.returncode = os.waitstatus_to_exitcode(status)
            errors.seek(0)
            events = (json.loads(line) for line in errors if line.startswith(b'{'))
            census, = [event for event in events if event.get('event') == 'heap_census']
            output.seek(0)
            stdout = output.read()
        assert census['event'] == 'heap_census'
        evidence.mark('case_complete', case=name, status=child.returncode,
                      peak_rss_kib=usage.ru_maxrss,
                      seconds=round(time.monotonic() - start, 3), census=census)
        assert child.returncode == expected_exit
        if expected_exit == 0:
            assert census['heap']['objects']['traced'] == (count + 1 if retain else 1)
            assert stdout == b'done'
            stored = census['heap']['objects']['stored']
            if reclaim:
                assert 1 <= stored <= 1025
            else:
                assert stored == count + 1
        else:
            assert b'Allowed memory size' in stdout
            # A mid-loop failure can leave the current object in the top-level frame.
            if retain:
                assert census['heap']['objects']['traced'] == census['heap']['objects']['stored']
            else:
                assert census['heap']['objects']['traced'] in (1, 2)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--evidence', type=Path, required=True)
    args = parser.parse_args()
    if not hasattr(os, 'wait4'):
        parser.error('Linux wait4 is required for individual peak RSS measurement')
    with Evidence(args.evidence, 'heap-census') as evidence:
        evidence.group = process_cgroup(os.getpid())
        cases(args.binary.resolve(strict=True), evidence)
        evidence.mark('pass')


if __name__ == '__main__':
    main()
