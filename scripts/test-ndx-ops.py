"""Operational gates on loopback."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, ExitStack
import json
import math
import os
from pathlib import Path
import platform
import socket
import subprocess
import time

from ndx_c2 import (call, compile_go, count, daemon, provision, receiver, request,
                    run, server, url, wait)
from validation_evidence import OPENBSD, Supervision, openbsd_fds, process_memory


def metrics(tcp, name, label=''):
    status, text = request(tcp, '/_phc/metrics')
    assert status == 200
    values = [int(line.split()[-1]) for line in text.splitlines()
              if line.startswith(name + '{') and label in line]
    return sum(values)


def check_capacity(root, n, seconds=4):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        active = len(list(root.glob("active-*")))
        if active == n:
            return
        time.sleep(.02)
    raise AssertionError(f"lost capacity: {active} active, expected {n}")


def read(tcp, key):
    result = call(tcp, key, path=key, op='read')
    assert result == [200, 'read'], result
    return result


@contextmanager
def held(root):
    marker = root / 'hold'
    marker.touch()
    try:
        yield
    finally:
        marker.unlink()


def limited(future):
    result = future.result(timeout=1.5)
    assert result == ['rate_limited', 'LIMIT', False, False], result


def saturate(root, tcp, control):
    metric = ('phc_ndx_call_failures_total', 'category="rate_limited"')
    before = metrics(tcp, *metric)
    with ThreadPoolExecutor(34) as pool:
        with held(root):
            pending = [pool.submit(read, tcp, f'slot{i}') for i in range(32)]
            check_capacity(root, 32)
            if control:
                # A held request behaves like an unbounded queue. Apply the
                # same response deadline used for the two overflow writes.
                try:
                    limited(pending[-1])
                except TimeoutError:
                    print('Control rejected a stalled response')
                else:
                    raise AssertionError('missed unbounded wait')
            start = time.monotonic()
            overflow = [pool.submit(call, tcp, 'overflow') for _ in range(2)]
            for future in overflow:
                limited(future)
            elapsed = time.monotonic() - start
            assert elapsed < 1.5
            assert metrics(tcp, *metric) == before + 2
            assert metrics(tcp, 'phc_ndx_ambiguous_writes_total') == 0
        for future in pending:
            future.result(timeout=5)
    read(tcp, 'drained')
    print('32 concurrent reads + two 429 LIMIT, metrics +2, drained, overflow ms',
          round(1000 * elapsed, 2))


def children(group, phc):
    return group.pids(phc.pid) if group else set()


def fds(pid):
    if OPENBSD:
        return len(openbsd_fds(pid))
    return len(os.listdir(f'/proc/{pid}/fd'))


def fd_counts(phc, broker, group):
    return [fds(phc.pid), fds(broker.pid), sum(map(fds, children(group, phc)))]


def wave(root, pool, tcp, n=4, control=False):
    with held(root):
        jobs = [pool.submit(read, tcp, f'warm{i}') for i in range(n)]
        check_capacity(root, n)
        if control:
            # Keep a real worker unavailable to a waiting fifth request.
            jobs.append(pool.submit(read, tcp, 'queued'))
            try:
                check_capacity(root, n+1, 1)
            except AssertionError as error:
                assert '4 active' in str(error)
                print('Control rejected unavailable worker:', error)
            else:
                raise AssertionError('missed lost worker capacity')
    for job in jobs:
        job.result(timeout=6)
    check_capacity(root, 0)


def churn(root, tcp, phc, broker, group):
    with ThreadPoolExecutor(5) as pool:
        wave(root, pool, tcp, control=True)
        time.sleep(.2)
        baseline = fd_counts(phc, broker, group)
        print('FD baseline (frontend, broker, worker sum)', baseline)
        for i in range(3):
            old = children(group, phc)
            with held(root):
                with ExitStack() as clients:
                    for j in range(4):
                        s = clients.enter_context(socket.create_connection(('127.0.0.1', tcp), timeout=3))
                        path = url('cancel', path=f'cancel{i}-{j}', op='read')
                        s.sendall(f'GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n'.encode())
                    check_capacity(root, 4)
                # Clients are gone but responses stay held until cancellation
                # propagates from PHP through the broker to all four handlers.
                check_capacity(root, 0)
            wave(root, pool, tcp)
            replaced = metrics(tcp, 'phc_supervised_worker_replacements_total')
            if group:
                current = children(group, phc)
                assert len(old) == len(current) == 4 and old.isdisjoint(current)
                assert replaced == 4 * (i + 1), replaced
            else:
                assert replaced == 0
            time.sleep(.2)
            after = fd_counts(phc, broker, group)
            print('Disconnects', 4*(i+1), 'replacements', replaced, 'FDs', after)
            assert all(a <= b for a, b in zip(after, baseline)), (baseline, after)


def frame(stream):
    data = bytearray()
    while not data.endswith(b'\r\n\r\n'):
        c = stream.recv(1)
        assert c and len(data) < 16384
        data.extend(c)
    remaining = next((int(line.split(b':')[1]) for line in data.splitlines()
                      if line.lower().startswith(b'content-length:')), 0)
    assert 0 <= remaining <= 65536
    while remaining:
        part = stream.recv(remaining)
        assert part
        remaining -= len(part)
        data.extend(part)
    return data


def upstream(sock):
    stream = socket.socket(socket.AF_UNIX)
    stream.settimeout(6)
    stream.connect(str(sock))
    return stream


def restart(binary, out, root, group):
    # A local one-request relay buffers the authentic identity reply while
    # the issuing daemon stops. The new daemon receives the unchanged POST.
    proxy = root / 'relay.sock'
    proxy.unlink(missing_ok=True)
    with (socket.socket(socket.AF_UNIX) as listener, ThreadPoolExecutor(1) as pool,
          server(binary, root, proxy, workers=2, group=group, timeout=7000) as (tcp, _)):
        listener.bind(str(proxy))
        listener.settimeout(5)
        listener.listen()
        with daemon(out, root) as (sock, old):
            attempt = pool.submit(call, tcp, 'restart')
            client = listener.accept()[0]
            client.settimeout(5)
            with upstream(sock) as first:
                get = frame(client)
                assert get.startswith(b'GET /broker/v1/identity ')
                first.sendall(get)
                identity = frame(first)
                assert b'ndx-request-id:' in identity.lower()
        assert old.poll() is not None
        # Let subsequent PHC requests connect directly to the replacement.
        proxy.unlink()
        with client, daemon(out, root) as (sock, new), upstream(sock) as second:
            assert old.pid != new.pid
            os.rename(sock, proxy)
            client.sendall(identity)
            post = frame(client)
            assert post.startswith(b'POST /broker/v1/call ')
            second.sendall(post)
            response = frame(second)
            assert response.startswith(b'HTTP/1.1 403') and response.endswith(b'REPLAY\n')
            client.sendall(response)
            assert attempt.result(timeout=2) == ['replay', 'REPLAY', False, False]
            assert call(tcp, 'restart') == [200, '1'] and count(tcp) == (1, 1)
            print('Daemon replacement after identity -> 403 REPLAY, next call committed once')
        proxy.unlink(missing_ok=True)


def prepare(source, out, root):
    # Time the pinned broker's actual per-request Dial. This includes overlay
    # TCP and mTLS, but excludes HTTP/2 request/response and receiver work.
    original = source / 'broker/broker.go'
    hook = 'conn, current, err := s.engine.Dial(ctx, ref)'
    assert original.read_text().count(hook) == 1
    timed = root / 'timed.go'
    timed.write_text(original.read_text().replace(hook, 'started := time.Now()\n' + hook +
                     '\nprintln("dial_ns", time.Since(started).Nanoseconds())'))
    overlay = root / 'timed.json'
    overlay.write_text(json.dumps({'Replace': {str(original): str(timed)}}))
    compile_go(source, out / 'timed-netd', '-overlay=' + str(overlay), './cmd/ndx-netd')


def percentiles(ns):
    ordered = sorted(ns)
    return [round(ordered[math.ceil(len(ns)*p/100)-1]/1e6, 3) for p in (50, 95, 99)]


def benchmark(binary, out, root, group, provider, mode):
    sock = root / 'timed.sock'
    timing = root / 'timing.log'
    with timing.open('wb') as log, subprocess.Popen(
            [out / 'timed-netd', 'serve', '--socket', sock, '--uid', str(os.geteuid()),
             '--state', 'alice.json', '--bundle', 'active.bundle'], cwd=root, stderr=log) as broker:
        try:
            wait(broker, sock.is_socket)
            with server(binary, root, sock, workers=4, group=group, timeout=7000) as (tcp, phc):
                for op in ['read', 'write']:
                    def sample(i):
                        start = time.perf_counter_ns()
                        result = call(tcp, f'bench-{i}', op=op)
                        elapsed = time.perf_counter_ns() - start
                        assert result[0] == 200, result
                        return elapsed

                    for i in range(-5, 0):
                        sample(i)
                    offset = timing.stat().st_size
                    start = time.perf_counter()
                    latencies = [sample(i) for i in range(100)]
                    elapsed = time.perf_counter() - start
                    dials = [int(line.split()[1]) for line in timing.read_bytes()[offset:].splitlines()
                             if line.startswith(b'dial_ns ')]
                    assert len(dials) == len(latencies), len(dials)
                    assert all(0 < d < t for d, t in zip(dials, latencies))
                    workers = children(group, phc)
                    assert len(workers) == (4 if group else 0)
                    rss = [sum(process_memory(p)['VmRSS'] for p in ids)
                           for ids in [{phc.pid} | workers, {broker.pid}, {provider.pid}]]
                    print("BENCH", json.dumps(dict(mode=mode, op=op, samples=len(dials),
                          seconds=elapsed, rps=round(100/elapsed, 2), ms=percentiles(latencies),
                          dial_ms=percentiles(dials), rss_kib=rss, raw_ns=latencies, dial_ns=dials)))
                assert count(tcp) == (106, 106)
        finally:
            broker.terminate()
            broker.wait(8)


def exercise(binary, out, root):
    delegated = Supervision()
    print('Workload: 4 PHC workers, HTTP concurrency 1, 5 warmups, 100 samples/class, 2-byte C2 body')
    print('OS', platform.system(), platform.release(), platform.machine(), 'CPUs', os.cpu_count())
    if OPENBSD:
        subprocess.run(['sysctl', 'hw.model', 'hw.physmem'], check=True)
    else:
        print('CPU', next(s for s in Path('/proc/cpuinfo').read_text().splitlines()
                          if s.startswith('model name')))
        print(Path('/proc/meminfo').read_text().splitlines()[0])
    for mode, group in [('threaded', None), ('supervised', delegated)]:
        print('Backend', mode)
        work = root / mode
        work.mkdir(mode=0o700)
        provision(out, work)
        with receiver(out, work) as provider:
            restart(binary, out, work, group)
            with daemon(out, work) as (sock, broker):
                with server(binary, work, sock, workers=34, group=group, timeout=7000) as (tcp, _):
                    saturate(work, tcp, True)
                with server(binary, work, sock, workers=4, group=group, timeout=7000) as (tcp, phc):
                    churn(work, tcp, phc, broker, group)
                with server(binary, work, sock, workers=34, group=group, timeout=7000) as (tcp, _):
                    saturate(work, tcp, False)
                    assert count(tcp) == (1, 1)
            benchmark(binary, out, work, group, provider, mode)


if __name__ == '__main__':
    run(exercise, prepare)
