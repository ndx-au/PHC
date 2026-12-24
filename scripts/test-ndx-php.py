"""Real HTTP -> PHP -> two ndx-netd processes -> PHP -> SQLite qualification."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager, ExitStack
import hashlib
import http.client
import json
import os
from pathlib import Path
import runpy
import socket
import sqlite3
import subprocess
import time

from ndx_c2 import HERE, compile_go, daemon, port, run, running, server, wait
from validation_evidence import OPENBSD, Supervision, child_pids, openbsd_fds

ONLINE = runpy.run_path(str(HERE / 'test-ndx-online.py'))
APP = HERE.parent / 'examples/ndx-php-to-php'
EDGE = (APP / 'edge/public/index.php').read_text()
BACKEND = (APP / 'backend/public/index.php').read_text()
UID = os.geteuid()


def call(tcp, key=None, body='{}'):
    conn = http.client.HTTPConnection('127.0.0.1', tcp, timeout=9)
    try:
        if key is None:
            conn.request('GET', '/index.php')
        else:
            conn.request('POST', '/index.php', body, {'Content-Type': 'application/json', 'Operation-Id': key})
        response = conn.getresponse()
        return response.status, response.read().decode()
    finally:
        conn.close()


def tcp_listeners(pid):
    if OPENBSD:
        # Require the backend and workers to have no TCP sockets at all.
        return [fd for fd in openbsd_fds(pid)
                if fd[4] in ('internet', 'internet6') and 'tcp' in fd]
    proc = Path('/proc') / str(pid)
    fds = set()
    for fd in (proc / 'fd').iterdir():
        try:
            fds.add(os.readlink(fd))
        except FileNotFoundError:
            pass
    return [cols[1] for version in ['tcp', 'tcp6']
            for line in (proc / 'net' / version).read_text().splitlines()[1:]
            if (cols := line.split())[3] == '0A' and f'socket:[{cols[9]}]' in fds]


def check_workers(process, group, listener):
    assert bool(tcp_listeners(process.pid)) == listener
    children = child_pids(process.pid)
    assert len(children) == (4 if group else 0)
    for pid in children:
        assert not tcp_listeners(pid)
        if OPENBSD:
            assert os.getpgid(pid) == pid
            continue
        cgroup = Path(f'/proc/{pid}/cgroup').read_text().strip().split('::')[1]
        assert Path('/sys/fs/cgroup' + cgroup).parent == group.cgroup
        assert '/phc-worker-' in cgroup


def instrument(source):
    # Only the disposable copy contains fault injection. The held transaction
    # would commit after six seconds if cancellation did not reach PHP.
    marker = "$db->exec('COMMIT');"
    assert source.count(marker) == 1
    return source.replace(marker, """
    if ($peer['operation_id'] === 'abort') {
        http_response_code(503);
        exit('aborted');
    }
    if ($peer['operation_id'] === 'held') {
        file_put_contents(__DIR__.'/../held', 'started');
        for ($i=0;$i<600;$i++) { usleep(10000); }
    }
    """ + marker + """
    if ($peer['operation_id'] === 'lost') {
        file_put_contents(__DIR__.'/../committed', 'done');
        while (file_exists(__DIR__.'/../committed')) { usleep(10000); }
    }
    """)


def configure(root, group):
    app = root / 'app'
    public = app / 'public'
    public.mkdir(parents=True)
    (public / 'jobs').mkdir()
    (public / 'jobs/item').write_text('shadow')
    (public / 'index.php').write_text(BACKEND)
    sock = root / 'phc.sock'
    text = f"""[server]
http_enabled=false
workers=4
mode="worker"
document_root="public"
max_body_mb=1
max_upload_mb=1
max_static_mb=1
request_timeout_secs=12
{group.config if group else ''}
[sandbox]
allow_network=false
allow_file_databases=true
[ndx.ingress]
enabled=true
socket="{sock}"
expected_adapter_uid={UID}
"""
    routes = []
    for name, action, level, method, path, number in [
            ('inventory', 'read', 1, 'GET', '/items/count', 443),
            ('jobs', 'invoke', 2, 'POST', '/jobs/item', 444)]:
        text += f"""[ndx.ingress.services.{name}]
service="{name}"
action="{action}"
consequence={level}
method="{method}"
path="{path}"
handler="index.php"
"""
        routes.append(dict(name=name, action=action, consequence=level, protocol=6,
                           port=number, target=str(sock), expected_target_uid=UID))
    (app / 'phc.toml').write_text(text)
    (root / 'ingress.json').write_text(json.dumps({'services': routes}))
    return app


@contextmanager
def backend(binary, root):
    app = root / 'app'
    sock = root / 'phc.sock'
    with running([binary, 'serve', app / 'phc.toml'], app) as process:
        wait(process, sock.is_socket)
        assert not tcp_listeners(process.pid)
        yield process
    assert process.returncode == 0 and not sock.exists()


@contextmanager
def network(out, root, online):
    cmd = [out / 'ndx-netd', 'serve', '--ingress', 'ingress.json', '--state', 'provider.json']
    if not online:
        cmd.extend(['--bundle', 'active.bundle'])
    with running(cmd, root) as provider, daemon(out, root) as (_, alice), daemon(out, root, 'bob') as (_, bob):
        yield provider, alice, bob


def counts(db):
    return db.execute('SELECT (SELECT count(*) FROM effects), count(*) FROM ledger').fetchone()


def duplicates(db, tcp, key):
    before = counts(db)
    with ThreadPoolExecutor(4) as pool:
        replies = list(pool.map(lambda _: call(tcp, key), range(4)))
    after = counts(db)
    print('Four concurrent attempts', key, replies, before, '->', after)
    assert all(r[0] == 200 for r in replies)
    assert after == (before[0]+1, before[1]+1), 'duplicate mutations'
    assert all(r == replies[0] for r in replies)
    return replies[0]


def check(binary, out, root, online, group):
    with ExitStack() as stack:
        if online:
            stack.enter_context(ONLINE['directory'](out, root, 'init-ingress'))
        else:
            root.mkdir(mode=0o700)
            subprocess.run([out / 'receiver', 'init-ingress', f'127.0.0.1:{port(socket.SOCK_DGRAM)}'],
                           check=True, cwd=root)
        app = configure(root, group)
        db = sqlite3.connect(app / 'state.sqlite', isolation_level=None, timeout=1.5)
        stack.callback(db.close)
        db.executescript((APP / 'backend/schema.sql').read_text())
        servers = stack.enter_context(ExitStack())
        phc = servers.enter_context(backend(binary, root))
        net = stack.enter_context(ExitStack())
        procs = net.enter_context(network(out, root, online))
        edges = [stack.enter_context(server(binary, root, root / (name+'.sock'), workers=4,
                                            group=group, timeout=3500, php=EDGE))
                 for name in ('alice', 'bob')]
        alice, bob = [edge[0] for edge in edges]
        wait(procs[0], lambda: call(alice) == (200, '0'))
        check_workers(phc, group, False)
        for _, process in edges:
            check_workers(process, group, True)
        print('PASS worker placement, ingress only, zero TCP listeners, C1', call(alice))
        original = duplicates(db, alice, 'shared')
        assert original == (200, '1')
        assert call(alice, 'shared', '{ }') == (409, 'conflict')
        assert call(alice, 'shared', '{"other":1}') == (409, 'conflict')
        assert call(bob, 'shared') == (200, '2')
        ids = {json.loads((root / (n+'.json')).read_text())['DeviceID'] for n in ['alice', 'bob']}
        rows = db.execute('SELECT peer_device_id, digest, incarnation, capability, grant_id, network FROM ledger').fetchall()
        assert {r[0] for r in rows} == ids and len(rows) == 2
        assert all(r[1] == hashlib.sha256(b'4:POST10:/jobs/item2:{}').hexdigest() for r in rows)
        assert all(len(x) == 64 for r in rows for x in r[2:])
        print('PASS conflict, exact digest and both verified principals with distinct results')
        # Keep fault hooks out of the initial workload and deployed example.
        servers.close()
        (app / 'public/index.php').write_text(instrument(BACKEND))
        phc = servers.enter_context(backend(binary, root))
        assert call(alice, 'abort') == (503, 'aborted')
        assert counts(db) == (2, 2)
        print('PASS precommit exit rolled back both changes')
        with ThreadPoolExecutor(1) as pool:
            pending = pool.submit(call, alice, 'lost')
            wait(phc, (app / 'committed').exists)
            assert counts(db) == (3, 3) and not pending.done()
            # Drop the real broker connection after observing COMMIT.
            procs[1].kill()
            procs[1].wait(5)
            (app / 'committed').unlink()
            lost = pending.result(timeout=5)
            print('Postcommit broker loss', lost, counts(db))
            assert lost[0] == 502 and json.loads(lost[1])[2] is True
            _, replacement = net.enter_context(daemon(out, root))
            procs = (procs[0], replacement, procs[2])
        assert call(alice, 'lost') == (200, '3')
        servers.close()
        servers.enter_context(backend(binary, root))
        assert call(alice, 'lost') == (200, '3') and counts(db) == (3, 3)
        assert call(alice, 'shared') == original
        print('PASS stored response before and after backend restart', counts(db))

        with ThreadPoolExecutor(1) as pool:
            pending = pool.submit(call, alice, 'held')
            wait(procs[0], (app / 'held').exists)
            assert not pending.done()
            with closing(sqlite3.connect(app / 'state.sqlite', timeout=0)) as probe:
                try:
                    probe.execute('BEGIN IMMEDIATE')
                except sqlite3.OperationalError as error:
                    assert error.sqlite_errorcode == sqlite3.SQLITE_BUSY
                    print('PASS control observed SQLITE_BUSY before withdrawal')
                else:
                    raise AssertionError('held transaction did not own writer lock')
            start = time.monotonic()
            if online:
                subprocess.run([out / 'receiver', 'revoke'], cwd=root, check=True, timeout=6)
            else:
                # Mode 0 loads a signed static bundle at startup only.
                net.close()
                (root / 'withdrawn.bundle').replace(root / 'active.bundle')
                procs = net.enter_context(network(out, root, online))
            for name, proc in zip(['provider', 'alice', 'bob'], procs):
                wait(proc, lambda: ONLINE['view'](root, name)[0] == 2)
            # An independent writer must acquire SQLite well before the held
            # request's natural completion, even if the broker closed first.
            db.execute('BEGIN IMMEDIATE')
            db.execute('ROLLBACK')
            elapsed = time.monotonic() - start
            assert elapsed < 3 and counts(db) == (3, 3)
            result = pending.result(timeout=5)
            print('PASS cancellation, signed generation 2, writer released in', elapsed, result)
            assert result[0] != 200
        denied = call(alice, 'shared')
        print('Revoked retry', denied)
        assert denied[0] == 502 and json.loads(denied[1])[:2] == ['auth_denied', 'DENIED']
        assert call(alice) == (200, '3') and call(bob, 'shared') == (200, '2')
        assert counts(db) == (3, 3)
        print('PASS revoked write denied while read and second writer remain live')

        servers.close()
        broken = BACKEND.replace('if ($old !== false)', 'if (false)').replace(
            'INSERT INTO ledger', 'INSERT OR REPLACE INTO ledger')
        (app / 'public/index.php').write_text(broken)
        servers.enter_context(backend(binary, root))
        try:
            duplicates(db, bob, 'broken')
        except AssertionError as error:
            assert str(error) == 'duplicate mutations' and counts(db) == (7, 4)
            print('PASS known-bad control detected four mutations')
        else:
            raise AssertionError('missed missing deduplication')


def exercise(binary, out, scratch):
    backends = [b.strip() for b in os.environ.get('PHC_NDX_BACKENDS', 'threaded,supervised').split(',') if b.strip()]
    assert backends and set(backends) <= {'threaded', 'supervised'}, backends
    delegated = Supervision() if 'supervised' in backends else None
    for kind, group in [(b, delegated if b == 'supervised' else None) for b in backends]:
        for mode in [0, 1]:
            print('Mode', mode, kind, flush=True)
            check(binary, out, scratch / f'{kind}-{mode}', mode, group)
            print('PASS Mode', mode, kind)


def prepare(source, out, _):
    vectors = source / 'ingress/phc/testdata/frames.json'
    assert vectors.read_bytes() == (HERE.parent / 'crates/phc-ext/src/ndx/fixtures/frames.json').read_bytes()
    print('PASS Go fixture byte comparison', hashlib.sha256(vectors.read_bytes()).hexdigest())
    compile_go(source, out / 'ndx-ipd', './cmd/ndx-ipd')


if __name__ == '__main__':
    run(exercise, prepare)
