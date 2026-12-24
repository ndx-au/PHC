#!/usr/bin/env python3
"""Execute prebuilt Linux x86_64 fuzz targets inside quota-limited containers.

Mounts only one binary, its corpus/artifacts and explicitly hashed runtime libraries.
No workspace, credentials, database, home directory or network is exposed.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import time

from validation_evidence import Evidence, process_cgroup

TARGETS = ('php_parser', 'fastcgi_params', 'fastcgi_transport', 'native_inputs',
           'multipart_body', 'array_walk_refs')
LIBRARIES = ('/lib/x86_64-linux-gnu/libstdc++.so.6', '/lib/x86_64-linux-gnu/libgcc_s.so.1',
    '/lib/x86_64-linux-gnu/libm.so.6', '/lib/x86_64-linux-gnu/libc.so.6', '/lib64/ld-linux-x86-64.so.2')


def sha(path):
    with Path(path).open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def command(*args, **kwargs):
    return subprocess.run(args, check=True, capture_output=True, text=True, timeout=15, **kwargs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary-dir', type=Path, required=True)
    parser.add_argument('--seeds', type=Path, default=Path('fuzz/seeds'))
    parser.add_argument('--output', type=Path, required=True, help='New owned result directory')
    parser.add_argument('--image', required=True, help='Locally available immutable image reference')
    parser.add_argument('--source-manifest', type=Path, required=True)
    parser.add_argument('--seconds', type=int, default=10)
    args = parser.parse_args()
    if not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_./:-]*@sha256:[0-9a-f]{64}', args.image):
        parser.error('Use an immutable image digest; images are never pulled implicitly')
    if not 1 <= args.seconds <= 3600:
        parser.error('Seconds must be between 1 and 3600')
    libraries = {name: sha(name) for name in LIBRARIES}
    args.output.mkdir(parents=True, mode=0o700, exist_ok=False)
    output = args.output.resolve()
    with Evidence(output / 'progress.jsonl', 'isolated-fuzz') as journal:
        journal.group = process_cgroup(os.getpid())
        run_targets(args, output, libraries, journal)
        journal.mark('pass')
    return 0


def run_targets(args, output, libraries, journal):
    results = {'platform': 'Linux x86_64', 'image': args.image,
        'source_manifest_sha256': sha(args.source_manifest), 'runtime_libraries': libraries,
        'bounds': {'memory_bytes': 1073741824, 'cpu_quota': 2, 'pids': 128,
            'cpu_seconds': args.seconds * 4 + 30, 'wall_seconds': args.seconds + 30,
            'file_bytes': 67108864, 'fds': 128}, 'targets': []}
    for target in TARGETS:
        journal.mark('target_start', target=target, seconds=args.seconds)
        binary = (args.binary_dir / target).resolve(strict=True)
        corpus = output / target / 'corpus'
        artifacts = output / target / 'artifacts'
        corpus.mkdir(parents=True)
        artifacts.mkdir()
        for seed in (args.seeds / target).iterdir():
            if seed.is_symlink() or not seed.is_file():
                raise ValueError('Seeds must be ordinary files')
            shutil.copyfile(seed, corpus / seed.name)
        token = secrets.token_hex(10)
        name = 'phc-fuzz-' + token
        run = ['docker', 'run', '-d', '--pull', 'never', '--name', name,
            '--label', 'org.phc.fuzz=' + token, '--user', f'{os.getuid()}:{os.getgid()}',
            '--network', 'none', '--read-only', '--cap-drop', 'ALL',
            '--security-opt', 'no-new-privileges', '--memory', '1g', '--memory-swap', '1g',
            '--cpus', '2', '--pids-limit', '128', '--ulimit', 'core=0',
            '--ulimit', 'nofile=128:128', '--ulimit', 'fsize=67108864:67108864',
            '--ulimit', f'cpu={args.seconds * 4 + 30}:{args.seconds * 4 + 30}',
            '--tmpfs', '/tmp:rw,noexec,nosuid,size=16m',
            '--tmpfs', '/var/lib/postgresql/data:rw,noexec,nosuid,size=1m',
            '-v', f'{binary}:/fuzzer:ro', '-v', f'{corpus}:/corpus:rw',
            '-v', f'{artifacts}:/artifacts:rw']
        for path in LIBRARIES:
            run += ['-v', f'{path}:{path}:ro']
        run += ['--entrypoint', '/fuzzer', args.image, '/corpus', '-seed=424242',
            f'-max_total_time={args.seconds}', '-timeout=5', '-rss_limit_mb=768', '-print_final_stats=1',
            '-max_len=16384', '-artifact_prefix=/artifacts/']
        start = time.monotonic()
        try:
            command(*run)
            # Observe actual cgroup controls, rather than inferring enforcement
            # solely from Docker command arguments. Short campaigns may exit first.
            controls = subprocess.run(['docker', 'exec', name, 'sh', '-c',
                'cat /sys/fs/cgroup/memory.max /sys/fs/cgroup/cpu.max /sys/fs/cgroup/pids.max'],
                capture_output=True, text=True, timeout=5)
            wait = subprocess.run(
                ['docker', 'wait', name], capture_output=True, text=True, timeout=args.seconds + 30, check=True)
            state = json.loads(command('docker', 'inspect', '--format', '{{json .State}}', name).stdout)
            log = command('docker', 'logs', name)
            campaign = log.stdout + log.stderr
            with (output / target / 'campaign.log').open('x') as stream:
                stream.write(campaign)
                stream.flush()
                os.fsync(stream.fileno())
            coverage = re.findall(r'\bDONE\s+cov:\s*(\d+)\s+ft:\s*(\d+)', campaign)
            stats = {key: int(value) for key, value in
                     re.findall(r'^stat::(\w+):\s*(\d+)\s*$', campaign, re.MULTILINE)}
            item = {'target': target, 'binary_sha256': sha(binary), 'exit': int(wait.stdout.strip()),
                'oom_killed': state['OOMKilled'], 'elapsed_seconds': round(time.monotonic() - start, 3),
                'observed_cgroup_controls': controls.stdout.splitlines() if controls.returncode == 0 else None,
                'coverage_edges': int(coverage[-1][0]) if coverage else None,
                'coverage_features': int(coverage[-1][1]) if coverage else None,
                'libfuzzer_stats': stats}
            results['targets'].append(item)
            write_results(output, results)
            journal.note('target_complete', **item)
            if item['exit'] or item['oom_killed']:
                raise RuntimeError(f'{target} failed; retain and review its isolated corpus/artifacts')
            print(target, 'PASS', flush=True)
        finally:
            labels = subprocess.run(['docker', 'inspect', '--format', '{{index .Config.Labels "org.phc.fuzz"}}', name], capture_output=True, text=True, timeout=10)
            if labels.returncode == 0 and labels.stdout.strip() == token:
                command('docker', 'rm', '-f', name)


def write_results(output, results):
    temporary = output / 'results.tmp'
    with temporary.open('w') as stream:
        json.dump(results, stream, indent=2)
        stream.write('\n')
        stream.flush()
        os.fsync(stream.fileno())
    temporary.replace(output / 'results.json')
    directory = os.open(output, os.O_DIRECTORY)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)


if __name__ == '__main__':
    raise SystemExit(main())
