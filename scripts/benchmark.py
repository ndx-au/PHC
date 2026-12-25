#!/usr/bin/env python3
"""Small bounded local benchmark; requires an already built release PHC binary."""
import argparse
import concurrent.futures
from collections import Counter
import http.client
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import socket
import subprocess
import tempfile
import threading
import time

from validation_evidence import Evidence, delegate_memory, group_memory, process_cgroup


def latency_summary(histogram, seconds):
    count = sum(histogram.values())
    if not count:
        raise RuntimeError('soak produced no measurements in interval')
    stats = {'requests': count, 'requests_per_second': round(count / seconds, 3)}
    for p in (50, 95, 99):
        remaining = math.ceil(p * count / 100)
        for bucket in sorted(histogram):
            remaining -= histogram[bucket]
            if remaining <= 0:
                stats[f'p{p}_ms'] = bucket / 10
                break
    return stats


def soak_dynamic(request, process, group, evidence, run, clients, workers, warmup_seconds, soak_seconds):
    """Measure verified responses by completion time with fixed 0.1 ms bins."""
    measurement_start = time.perf_counter() + warmup_seconds
    measurement_end = measurement_start + soak_seconds
    stop = threading.Event()
    records = []
    previous_workers = None

    def snapshot():
        nonlocal previous_workers
        timing = time.perf_counter() - measurement_start
        memory = group_memory(group)
        slots = [
            (path / 'cgroup.procs').read_text().split()
            for path in sorted(group.glob('phc-worker-*'))
        ]
        if len(slots) != workers or any(len(pids) != 1 for pids in slots):
            raise RuntimeError('soak needs one active process in each worker cgroup')
        resident = sorted(pid for processes in slots for pid in processes)
        _, metrics, _ = request('/_phc/metrics')
        replacements = [int(line.rsplit(b' ', 1)[-1]) for line in metrics.splitlines()
                        if line.startswith(b'phc_supervised_worker_replacements_total{')]
        if len(replacements) != workers:
            raise RuntimeError('soak worker replacement metrics are incomplete')
        if not all(isinstance(memory[key], int) for key in ('current_bytes', 'peak_bytes')):
            raise RuntimeError('soak service memory metrics are incomplete')
        records.append({
            'seconds': timing,
            'current_bytes': memory['current_bytes'],
            'peak_bytes': memory['peak_bytes'],
            'oom_kills': memory['events']['oom_kill'],
            'worker_count': len(resident),
            'worker_starts': workers + sum(replacements),
            'replacement_count': sum(replacements),
            'worker_set_changed': previous_workers is not None and resident != previous_workers,
        })
        previous_workers = resident
        evidence.note('soak_memory', run=run, **records[-1])

    def traffic():
        minutes = [Counter() for _ in range(0, soak_seconds, 60)]
        maximum = 0.0
        try:
            while not stop.is_set() and time.perf_counter() < measurement_end:
                latency_ms, body, _ = request('/dynamic.php')
                if body != b'4950':
                    raise RuntimeError('soak route returned an unexpected body')
                finished = time.perf_counter()
                if measurement_start <= finished < measurement_end:
                    minute = int((finished - measurement_start) // 60)
                    maximum = max(latency_ms, maximum)
                    # Cap overflow in one bucket well above the latency gate.
                    minutes[minute][min(math.ceil(latency_ms * 10), 60_001)] += 1
        except Exception:
            stop.set()
            raise
        return minutes, maximum

    evidence.mark('soak_warmup', run=run, seconds=warmup_seconds)
    with concurrent.futures.ThreadPoolExecutor(max_workers=clients) as pool:
        futures = [pool.submit(traffic) for _ in range(clients)]
        try:
            for seconds in [*range(0, soak_seconds, 60), soak_seconds]:
                at = measurement_start + seconds
                if stop.wait(max(0, at - time.perf_counter())):
                    break
                if process.poll() is not None:
                    raise RuntimeError('soak server stopped')
                if seconds == 0:
                    evidence.mark('soak_measurement', run=run, seconds=soak_seconds)
                snapshot()
        finally:
            stop.set()
        results = [future.result() for future in futures]

    total = Counter()
    for i, interval in enumerate(zip(*(result[0] for result in results))):
        minute = sum(interval, Counter())
        total.update(minute)
        duration = min(60, soak_seconds - 60 * i)
        records[i + 1].update(latency_summary(minute, duration), interval_seconds=duration)

    times = [r['seconds'] / 60 for r in records]
    mib = [r['current_bytes'] / (1024 * 1024) for r in records]
    mean_time = sum(times) / len(times)
    mean_mib = sum(mib) / len(mib)
    growth = (sum((t - mean_time) * (m - mean_mib) for t, m in zip(times, mib))
              / sum((t - mean_time) ** 2 for t in times))
    summary = latency_summary(total, soak_seconds)
    failures = []
    if summary['requests'] < 500 * soak_seconds or summary['p95_ms'] > 20:
        failures.append('dynamic throughput or p95 outside budget')
    if growth > 1:
        failures.append('service memory growth above 1 MiB per minute')
    if any(r['worker_set_changed'] or r['oom_kills'] or r['replacement_count'] for r in records):
        failures.append('worker changed or service reported an OOM kill')
    return {
        **summary,
        'threshold_failures': failures,
        'warmup_seconds': warmup_seconds,
        'seconds': soak_seconds,
        'max_ms': round(max(r[1] for r in results), 3),
        'service_growth_mib_per_minute': growth,
        'memory_samples': records,
    }


def qualification_failures(runs):
    failures = []
    for i, result in enumerate(runs, 1):
        failures.extend(f'run {i}: {failure}' for failure in result['dynamic_soak']['threshold_failures'])
        for name, measurements in result['results'].items():
            if measurements['requests_per_second'] < 500 or measurements['p95_ms'] > 20:
                failures.append(f'run {i}: {name} outside throughput or p95 budget')
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--build-profile', choices=('release', 'debug'), default='release')
    parser.add_argument('--binary', default='target/release/phc')
    parser.add_argument('--requests', type=int, default=40)
    parser.add_argument('--concurrency', type=int, default=4)
    parser.add_argument('--workers', type=int, default=4)
    backend = parser.add_mutually_exclusive_group()
    backend.add_argument('--delegate-memory', action='store_true',
                         help='Use the memory controller of a fresh delegated systemd unit')
    backend.add_argument('--supervised-cgroup', type=Path, help='Delegated cgroup v2 parent for supervised PHP workers')
    parser.add_argument('--evidence', type=Path, help='Sync stage and memory evidence to a new JSONL file')
    parser.add_argument('--runs', type=int, default=1, help='Independent server starts for variance (1..8)')
    parser.add_argument('--batches', type=int, default=3, help='Repeated warm batches for growth observation (1..16)')
    parser.add_argument('--output', default='docs/benchmark-baseline.json')
    parser.add_argument('--postgres', action='store_true', help='Use only generated PHC_TEST_PG_* credentials from test-postgres.sh')
    parser.add_argument('--soak-seconds', type=int, default=0,
                        help='Seconds of sustained warm dynamic traffic (requires delegated workers)')
    parser.add_argument('--qualify-soak', action='store_true', help='Enforce the P04 thresholds on the specified supervised soak')
    parser.add_argument('--warmup-seconds', type=int, default=300,
                        help='Warm-up before measuring a soak')
    args = parser.parse_args()
    if not 0 <= args.soak_seconds <= 7200 or not 0 <= args.warmup_seconds <= 900:
        parser.error('soak seconds must be 0..7200 and warm-up seconds 0..900')
    if args.soak_seconds and not (args.supervised_cgroup or args.delegate_memory):
        parser.error('soak requires the supervised backend')
    if args.qualify_soak and (
            args.build_profile != 'release' or args.workers != 4 or args.concurrency != 4 or args.runs < 3
            or args.warmup_seconds < 300 or args.soak_seconds < 1800):
        parser.error('qualification requires a release build, four workers and clients, three runs, and 300/1800 second warm-up/soak')
    if not 1 <= args.requests <= 10000 or not 1 <= args.concurrency <= 64:
        parser.error('requests must be 1..10000 and concurrency 1..64')
    if not 1 <= args.runs <= 8 or not 1 <= args.batches <= 16:
        parser.error('runs must be 1..8 and batches must be 1..16')
    if not 1 <= args.workers <= 128:
        parser.error('workers must be 1..128')
    if args.supervised_cgroup and not args.supervised_cgroup.is_absolute():
        parser.error('supervised benchmarks need an absolute cgroup path')
    if (args.supervised_cgroup or args.delegate_memory) and Path(args.output) == Path('docs/benchmark-baseline.json'):
        parser.error('set --output to a new path for supervised evidence')
    if args.postgres and not all(os.environ.get(k) for k in ('PHC_TEST_PG_DSN', 'PHC_TEST_PG_USER', 'PHC_TEST_PG_PASS')):
        parser.error('PostgreSQL requires the disposable test script environment')
    if args.delegate_memory:
        args.supervised_cgroup = delegate_memory()
    with Evidence(args.evidence, 'benchmark-supervised' if args.supervised_cgroup else 'benchmark-threads') as evidence:
        evidence.group = args.supervised_cgroup or process_cgroup(os.getpid())
        return run_benchmark(args, evidence)


def run_benchmark(args, evidence):
    binary = str(Path(args.binary).resolve())
    binary_sha256 = hashlib.sha256(Path(binary).read_bytes()).hexdigest()
    evidence.mark('artifact', sha256=binary_sha256, concurrency=args.concurrency, workers=args.workers)

    def one_run(run):
        evidence.mark("benchmark_start", run=run)
        with tempfile.TemporaryDirectory(prefix='phc-benchmark-') as temp:
            root = Path(temp)
            public = root / 'app/public'
            public.mkdir(parents=True)
            scripts = {
                'shutdown.php': "<?php file_put_contents(__DIR__.'/../shutdown-started','1'); while(true) {}",
                'dynamic.php': "<?php $x=0; for($i=0;$i<100;$i++) $x+=$i; echo $x;",
                'session.php': "<?php session_start(); $_SESSION['n']=($_SESSION['n']??0)+1; echo $_SESSION['n'];",
                'upload.php': "<?php echo file_get_contents($_FILES['doc']['tmp_name']);",
                'sqlite.php': "<?php $p=new PDO('sqlite::memory:'); echo $p->query('SELECT 42')->fetchColumn();",
                'postgres.php': "<?php $p=new PDO(getenv('PHC_TEST_PG_DSN'),getenv('PHC_TEST_PG_USER'),getenv('PHC_TEST_PG_PASS')); echo $p->query('SELECT 42')->fetchColumn();",
            }
            for name, source in scripts.items():
                (public / name).write_text(source)
            (public / 'asset.txt').write_text('asset')
            with socket.socket() as reservation:
                reservation.bind(('127.0.0.1', 0))
                port = reservation.getsockname()[1]
            config = root / 'phc.toml'
            supervised = ''
            if args.supervised_cgroup:
                supervised = 'backend = "supervised"\n[supervision]\ncgroup = ' + json.dumps(str(args.supervised_cgroup)) + '\n'
            config.write_text(f'''[http]
listen = "127.0.0.1:{port}"
document_root = "app/public"
max_in_flight = "auto"
max_body_mb = 1
max_upload_mb = 1
max_static_mb = 1
buffer_budget_mb = 8
[limits]
request_timeout_secs = 3
[runtime]
workers = {args.workers}
{supervised}
[php.session]
save_path = "state/sessions"
[sandbox]
allow_network = {str(args.postgres).lower()}
env_allowlist = ["PHC_TEST_PG_*"]
''')
            peak_rss = [0]
            stop = threading.Event()
            report = None
            active = None
            with tempfile.TemporaryFile() as log:
                process = subprocess.Popen([binary, 'serve', str(config)], stdout=log, stderr=log)

                def sample():
                    while not stop.wait(0.01):
                        try:
                            for line in Path(f'/proc/{process.pid}/status').read_text().splitlines():
                                if line.startswith('VmRSS:'):
                                    peak_rss[0] = max(peak_rss[0], int(line.split()[1]))
                        except FileNotFoundError:
                            return

                sampler = threading.Thread(target=sample, daemon=True)
                sampler.start()

                def request(path, method='GET', body=None, headers=None):
                    connection = http.client.HTTPConnection('127.0.0.1', port, timeout=5)
                    started = time.perf_counter()
                    try:
                        connection.request(method, path, body=body, headers=headers or {})
                        response = connection.getresponse()
                        data = response.read()
                        if response.status != 200:
                            raise RuntimeError(f'{path}: HTTP {response.status}')
                        return (time.perf_counter() - started) * 1000, data, response.getheaders()
                    finally:
                        connection.close()

                try:
                    deadline = time.monotonic() + 10
                    while True:
                        try:
                            request('/_phc/health')
                            break
                        except OSError:
                            if process.poll() is not None or time.monotonic() >= deadline:
                                raise RuntimeError('benchmark server failed to start')
                            time.sleep(0.02)
                    cold, data, _ = request('/dynamic.php')
                    if data != b'4950':
                        raise RuntimeError('unexpected cold dynamic response')
                    _, _, headers = request('/session.php')
                    cookie = next(v.split(';', 1)[0] for k, v in headers if k.lower() == 'set-cookie')
                    multipart = b'--B\r\nContent-Disposition: form-data; name="doc"; filename="doc.txt"\r\n\r\ncontent\r\n--B--\r\n'
                    cases = [
                        ('warm_dynamic', '/dynamic.php', 'GET', None, {}, b'4950'),
                        ('static', '/asset.txt', 'GET', None, {}, b'asset'),
                        ('same_session', '/session.php', 'GET', None, {'Cookie': cookie}, None),
                        ('multipart', '/upload.php', 'POST', multipart, {'Content-Type': 'multipart/form-data; boundary=B'}, b'content'),
                        ('sqlite', '/sqlite.php', 'GET', None, {}, b'42'),
                    ]
                    if args.postgres:
                        cases.append(('postgres', '/postgres.php', 'GET', None, {}, b'42'))

                    def summarise(latencies, elapsed):
                        ordered = sorted(latencies)
                        return {
                            'requests': len(ordered),
                            'requests_per_second': round(len(ordered) / elapsed, 2),
                            'p50_ms': round(ordered[math.ceil(len(ordered) * .50) - 1], 3),
                            'p95_ms': round(ordered[math.ceil(len(ordered) * .95) - 1], 3),
                            'p99_ms': round(ordered[math.ceil(len(ordered) * .99) - 1], 3),
                            'max_ms': round(ordered[-1], 3),
                        }

                    def run_case(name, path, method, body, hdrs, expected):
                        started = time.perf_counter()

                        def run(_):
                            latency, payload, _ = request(path, method, body, hdrs)
                            if expected is not None and payload != expected:
                                raise RuntimeError(f'{name}: unexpected response')
                            if expected is None and not payload.isdigit():
                                raise RuntimeError('session response is not a counter')
                            return latency

                        with concurrent.futures.ThreadPoolExecutor(max_workers=args.concurrency) as pool:
                            latencies = list(pool.map(run, range(args.requests)))
                        return summarise(latencies, time.perf_counter() - started)

                    results = {}
                    for name, path, method, body, hdrs, expected in cases:
                        evidence.mark('workload_start', run=run, workload=name)
                        results[name] = run_case(name, path, method, body, hdrs, expected)
                        evidence.mark('workload_complete', run=run, workload=name, **results[name])

                    growth = []
                    for batch in range(args.batches):
                        evidence.mark('growth_batch', run=run, batch=batch)
                        before_rss = peak_rss[0]
                        batch_stats = run_case(
                            f'growth_batch_{batch}', '/dynamic.php', 'GET', None, {}, b'4950'
                        )
                        growth.append({
                            'batch': batch,
                            'peak_rss_kib_after': peak_rss[0],
                            'rss_delta_kib': peak_rss[0] - before_rss,
                            **batch_stats,
                        })
                    _, counter, _ = request('/session.php', headers={'Cookie': cookie})
                    if int(counter) != args.requests + 2:
                        raise RuntimeError('lost session updates')
                    _, metrics, _ = request('/_phc/metrics')
                    selected_metrics = [
                        line for line in metrics.decode().splitlines()
                        if line.startswith(('phc_script_cache_entries ', 'phc_pgsql_pool_idle ', 'phc_rejected_busy_total '))
                    ]
                    report = {
                        'schema': 2,
                        'build': args.build_profile,
                        'binary_sha256': binary_sha256,
                        'os': platform.system(),
                        'architecture': platform.machine(),
                        'baseline_commit': subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip(),
                        'working_tree_modified': bool(subprocess.check_output(['git', 'status', '--porcelain'], text=True)),
                        'concurrency': args.concurrency,
                        'workers': args.workers,
                        'execution_backend': 'supervised' if args.supervised_cgroup else 'threads',
                        'cold_dynamic_ms': round(cold, 3),
                        'peak_sampled_rss_kib': peak_rss[0],
                        'results': results,
                        'repeated_request_growth': growth,
                        'final_metrics': selected_metrics,
                        'limitations': (
                            'Local smoke baseline; no PHP-FPM comparison, CPU isolation, sustained soak or profile. '
                            'RSS sampled every 10ms. Cold means first script parse in an already running server. '
                            'Variance across --runs is recorded separately; no regression threshold is asserted yet.'
                        ),
                    }

                    if args.soak_seconds:
                        report['limitations'] = (
                            'The dynamic soak is distinct from the short per-route batches. '
                            'Service charge includes the load generator in the delegated unit.'
                        )
                        report['dynamic_soak'] = soak_dynamic(
                            request, process, args.supervised_cgroup, evidence, run,
                            args.concurrency, args.workers, args.warmup_seconds, args.soak_seconds,
                        )
                    if args.supervised_cgroup:
                        workers = sorted(args.supervised_cgroup.glob('phc-worker-*'))
                        if len(workers) != args.workers:
                            raise RuntimeError('worker count changed')
                        report['worker_cgroups_before_shutdown'] = [group_memory(group, include_processes=True) for group in workers]
                    evidence.mark('active_shutdown', run=run)

                    def active_request():
                        try:
                            request('/shutdown.php')
                        except (OSError, RuntimeError):
                            pass

                    active = threading.Thread(target=active_request, daemon=True)
                    active.start()
                    active_deadline = time.monotonic() + 3
                    while not (root / 'app/shutdown-started').exists():
                        if time.monotonic() >= active_deadline:
                            raise RuntimeError('active shutdown workload did not start')
                        time.sleep(.005)
                finally:
                    shutdown_started = time.perf_counter()
                    process.terminate()
                    try:
                        process.wait(timeout=8)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=3)
                        raise RuntimeError('benchmark server required forced termination')
                    shutdown_ms = (time.perf_counter() - shutdown_started) * 1000
                    if report is not None:
                        report['active_shutdown_ms'] = round(shutdown_ms, 3)
                    if active is not None:
                        active.join(timeout=6)
                        if active.is_alive():
                            raise RuntimeError('active shutdown client did not finish')
                    stop.set()
                    sampler.join(timeout=1)
            if args.soak_seconds and process.returncode != 0:
                raise RuntimeError(f'soak server exited with status {process.returncode}')
            if report is None:
                raise RuntimeError('benchmark run produced no report')
            evidence.mark('benchmark_run_complete', run=run, shutdown_ms=report['active_shutdown_ms'])
            return report

    runs = [one_run(run) for run in range(args.runs)]
    primary = runs[0]
    if args.runs > 1:
        variance = {}
        for key in primary['results']:
            p50 = [r['results'][key]['p50_ms'] for r in runs]
            rps = [r['results'][key]['requests_per_second'] for r in runs]
            variance[key] = {
                'p50_ms_min': min(p50),
                'p50_ms_max': max(p50),
                'p50_ms_spread': round(max(p50) - min(p50), 3),
                'rps_min': min(rps),
                'rps_max': max(rps),
                'rps_spread': round(max(rps) - min(rps), 2),
            }
        primary = {
            **primary,
            'schema': 2,
            'runs': args.runs,
            'batches': args.batches,
            'variance': variance,
            'run_cold_dynamic_ms': [r['cold_dynamic_ms'] for r in runs],
            'run_peak_rss_kib': [r['peak_sampled_rss_kib'] for r in runs],
            'all_runs': runs,
        }
    else:
        primary['runs'] = 1
        primary['batches'] = args.batches
    failures = qualification_failures(runs) if args.qualify_soak else []
    if args.qualify_soak:
        primary['qualification_failures'] = failures
    Path(args.output).write_text(json.dumps(primary, indent=2) + '\n')
    evidence.mark('fail' if failures else 'pass', qualification_failures=failures)
    print(
        f'Wrote {args.output}: {len(primary["results"])} workloads, '
        f'{args.requests} requests, {args.runs} runs, {args.batches} growth batches'
    )

    return int(bool(failures))


if __name__ == '__main__':
    raise SystemExit(main())
