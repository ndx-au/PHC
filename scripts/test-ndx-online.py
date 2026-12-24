"""Exercise live Mode 1 streams, signed withdrawal, expiry and TLS rotation."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import json
import signal
import socket
import subprocess
import time

from ndx_c2 import (call, compile_go, count, daemon, port, receiver, run,
                    running, server, wait)

BASE = "31830d2a8c6dd71a36ba8f0cb3e07c995ad0d195"


def prepare(source, out, root):
    compile_go(source, out / 'ndx-ipd', './cmd/ndx-ipd')
    baseline = root / 'baseline'
    baseline.mkdir()
    archive = subprocess.check_output(['git', 'archive', BASE], cwd=source)
    subprocess.run(['tar', '-xf', '-'], input=archive, cwd=baseline, check=True)
    compile_go(baseline, out / 'old-netd', '-buildvcs=false', './cmd/ndx-netd')
    print("Renewal negative control", BASE)
    # A separate build injects only the certificate clock. WireGuard,
    # directory attestations and PHP deadlines continue to use wall time.
    engine = source / 'overlay/transport/engine.go'
    hook = 'newCertificateProvider(c.TLS, local.PeerIdentity, time.Now)'
    assert engine.read_text().count(hook) == 1
    injected = root / 'clock.go'
    injected.write_text(engine.read_text().replace('"time"', '"time"\n "os"').replace(hook, '''
        newCertificateProvider(c.TLS, local.PeerIdentity, func() time.Time {
            if _,err:=os.Stat("advance");err==nil{return time.Now().Add(26*time.Hour)}
            return time.Now()
        })'''))
    spec = root / 'overlay.json'
    spec.write_text(json.dumps({'Replace': {str(engine): str(injected)}}))
    overlay = '-overlay=' + str(spec)
    compile_go(source, out / 'clock-netd', overlay, './cmd/ndx-netd')
    compile_go(source, out / 'clock-receiver', overlay, root / 'ndx-c2.go', root / 'ndx-online.go')


@contextmanager
def directory(out, root, init='init'):
    root.mkdir(mode=0o700)
    address = f'127.0.0.1:{port()}'
    subprocess.run([out / 'receiver', init, f'127.0.0.1:{port(socket.SOCK_DGRAM)}',
                    'https://' + address], cwd=root, check=True)
    with running([out / 'ndx-ipd', 'serve', '--mode', '1', '--listen', address,
                  '--data-dir', 'state', '--bootstrap', 'bootstrap.json',
                  '--tls-cert', 'directory.pem', '--tls-key', 'directory.key'], root) as process:
        def listening():
            with socket.create_connection(('127.0.0.1', int(address.split(':')[1])), timeout=1):
                return True
        wait(process, listening)
        yield process


def view(root, name='alice'):
    pin = json.loads((root / (name + '.json')).read_text())['Pin']
    return pin['Generation'], pin['ViewSequence']


def check_pair(results):
    assert results[0] == [200, 'read'] and results[1][0] == 200, results


def denied(results):
    for pos, result in enumerate(results):
        assert result == ['auth_denied', 'DENIED', bool(pos), False], results


def pair(pool, tcp, key):
    return [pool.submit(call, tcp, key, path=key, op=op) for op in ['read', 'write']]


def collect(futures):
    return [f.result(timeout=8) for f in futures]


def active(root, process, n):
    wait(process, lambda: len(list(root.glob('active-*'))) == n)


def continuity(binary, out, root):
    with (directory(out, root) as ipd, receiver(out, root) as provider,
          daemon(out, root) as (sock, broker), daemon(out, root, 'bob', 'old-netd') as (old, legacy),
          server(binary, root, sock, timeout=7000) as (tcp, _),
          server(binary, root, old, timeout=7000) as (bad, _),
          ThreadPoolExecutor(4) as pool):
        hold = root / 'hold'
        first, other = view(root), view(root, 'bob')
        print('Initial persisted pins', first, other)
        # The unmodified directory renews every 30s. Start the requests just
        # before the next renewal, and release only after both durable pins move.
        time.sleep(max(0, min(first[1], other[1]) + 26 - time.time()))
        assert view(root) == first and view(root, 'bob') == other
        hold.touch()
        good = pair(pool, tcp, 'renew')
        broken = pair(pool, bad, 'baseline')
        active(root, provider, 4)
        wait(broker, lambda: view(root)[1] > first[1])
        wait(legacy, lambda: view(root, 'bob')[1] > other[1])
        assert view(root)[0] == first[0] == 1 and view(root, 'bob')[0] == other[0] == 1
        assert not any(f.done() for f in good)
        hold.unlink()
        current, stale = collect(good), collect(broken)
        print("Same generation", view(root), current, "baseline", view(root, 'bob'), stale)
        check_pair(current)
        try:
            check_pair(stale)
        except AssertionError:
            denied(stale)
        else:
            raise AssertionError("unpatched renewal unexpectedly passed")
        assert count(tcp) == (2, 2)

        # Pause the disposable publisher across the full signed lifetime.
        prior = view(root)
        ipd.send_signal(signal.SIGSTOP)
        try:
            time.sleep(max(0, prior[1] + 60 - time.time()))
            assert prior == view(root)
            expired = collect(pair(pool, tcp, 'renew'))
            print("Gap", prior, expired)
            assert expired == [['auth_denied', 'STALE', False, False]] * 2
        finally:
            ipd.send_signal(signal.SIGCONT)
        wait(broker, lambda: view(root)[1] > prior[1])
        recovered = collect(pair(pool, tcp, 'renew'))
        check_pair(recovered)
        assert recovered == current and count(tcp) == (2, 2)
        print("Renewed without restart", view(root), recovered)

        # A live session returning normally must fail the withdrawal gate.
        hold.touch()
        still_live = pair(pool, tcp, 'renew')
        active(root, provider, 2)
        hold.unlink()
        control = collect(still_live)
        check_pair(control)
        try:
            denied(control)
        except AssertionError:
            print("Control rejected usable sessions", control)
        else:
            raise AssertionError("withdrawal check accepted usable sessions")

        hold.touch()
        inflight = pair(pool, tcp, 'withdraw')
        active(root, provider, 2)
        (root / 'withdraw').touch()
        start = time.monotonic()
        subprocess.run([out / 'receiver', 'revoke'], cwd=root, timeout=6, check=True)
        wait(broker, lambda: view(root)[0] == 2)
        rejected = collect(inflight)
        elapsed = time.monotonic() - start
        print("Generation 2, signed revocation", rejected, "seconds", elapsed)
        denied(rejected)
        assert elapsed < 6
        hold.unlink()
        retry = collect(pair(pool, tcp, 'renew'))
        print("Retry of prior ledger key after withdrawal", retry)
        denied(retry)
        wait(provider, (root / 'detached').exists)
        assert provider.poll() is None
        print("Revoked provider still running with original engine")


def rotation(binary, out, root):
    with (directory(out, root), receiver(out, root, 'clock-receiver') as provider,
          daemon(out, root, executable='clock-netd') as (sock, broker),
          server(binary, root, sock, timeout=7000) as (tcp, _), ThreadPoolExecutor(4) as pool):
        hold = root / 'hold'
        hold.touch()
        before = pair(pool, tcp, 'before')
        active(root, provider, 2)
        (root / 'advance').touch()
        hold.unlink()
        existing = collect(before)
        fresh = collect(pair(pool, tcp, 'after'))
        check_pair(existing)
        check_pair(fresh)
        assert count(tcp) == (2, 2) and broker.poll() is None and provider.poll() is None
        print("TLS clock +26h active and fresh C1/C2", existing, fresh)


def exercise(binary, out, root):
    rotation(binary, out, root / 'rotate')
    continuity(binary, out, root / 'live')


if __name__ == '__main__':
    run(exercise, prepare)
