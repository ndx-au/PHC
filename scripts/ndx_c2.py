"""Controlled HTTP -> PHC -> broker -> HTTP/2 service qualification."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, ExitStack
import json
import os
from pathlib import Path
import runpy
import socket
import subprocess
import tempfile
from urllib.parse import urlencode

HERE = Path(__file__).resolve().parent
mode0 = runpy.run_path(str(HERE / "test-ndx-mode0.py"))
port, running, wait, request = (mode0[k] for k in ("port", "running", "wait", "request"))
PIN = "52c0239f0b8011863aadf972c33f4d77816d572e"


def git(source, *args):
    return subprocess.check_output(["git", *args], cwd=source, text=True).strip()


def build(source, out, root):
    revision = git(source, "rev-parse", "HEAD")
    assert revision in (PIN, "75d1d3aeb3404dee1377c39d3d693fd1b57afc21")
    assert not git(source, "status", "--porcelain")
    print("PHC", git(HERE, "rev-parse", "HEAD"), "upstream", revision)
    module = (source / "go.mod").read_text().split()[1]
    helpers = []
    for name in ('ndx-c2', 'ndx-online'):
        helper = root / (name + '.go')
        helper.write_text((HERE / (name + '.go.in')).read_text().replace("MODULE/", module + "/"))
        helpers.append(helper)
    out.mkdir(exist_ok=True)
    compile_go(source, out / "ndx-netd", "./cmd/ndx-netd")
    compile_go(source, out / "receiver", *helpers)


def compile_go(source, target, *paths):
    subprocess.run(["go", "build", "-mod=readonly", "-o", target, *paths],
                   cwd=source, check=True, env=dict(os.environ, CGO_ENABLED="0", GOFLAGS="-p=1"))


PHP = """<?php
if (!isset($_GET["key"])) { http_response_code(400); return; }
try {
 $p = ['id'=>$_GET['path']];
 if ($_GET['op']=='read') {
   $r=phc_ndx_call('read',$p);
 } else {
   $r=phc_ndx_invoke('write',$_GET['key'],$_GET['body'],$p);
 }
 echo json_encode([$r['status'],$r['body']]);
} catch (PhcNdxException $e) {
 echo json_encode([$e->getCategory(),$e->getWireCode(),$e->isAmbiguous(),$e->isRetryable()]);
}
"""


def url(key, body='{}', path='item', op='write'):
    return '/index.php?' + urlencode(dict(op=op, path=path, key=key, body=body))


def call(tcp, *args, **kwargs):
    status, data = request(tcp, url(*args, **kwargs))
    assert status == 200, (status, data)
    reply = json.loads(data)
    if len(reply) == 4:
        print("Exception", reply)
    return reply


def count(tcp):
    status, text = call(tcp, 'count', path='count', op='read')
    assert status == 200, (status, text)
    return tuple(map(int, text.split('/')))


@contextmanager
def server(binary, root, sock, workers=6, group=None, timeout=3500, php=PHP):
    tcp = port()
    app = root / str(tcp)
    public = app / 'public'
    public.mkdir(parents=True, exist_ok=True)
    (public / 'index.php').write_text(php)
    target = json.loads((root / 'provider.json').read_text())['DeviceID']
    config = app / 'phc.toml'
    config.write_text(f"""
[http]
max_body_mb=1
max_static_mb=1
max_upload_mb=1
max_in_flight=64
listen="127.0.0.1:{tcp}"
document_root="public"
request_log=false
[limits]
request_timeout_secs=25
[runtime]
workers={workers}
{group.config if group else ''}
[sandbox]
allow_network=false
[ndx]
enabled=true
socket="{sock}"
expected_broker_uid={os.geteuid()}
timeout_ms={timeout}
max_response_bytes=4096
max_calls_per_request=1
[ndx.operations.read]
target_device_id="{target}"
service="inventory"
action="read"
consequence=1
method="GET"
path="/items/{{id}}"
[ndx.operations.write]
target_device_id="{target}"
service="jobs"
action="invoke"
consequence=2
method="POST"
max_request_bytes=262144
path="/jobs/{{id}}"
""")
    with running([binary, "serve", config], app) as process:
        wait(process, lambda: request(tcp, "/_phc/health")[0] == 200)
        yield tcp, process


@contextmanager
def daemon(out, root, name='alice', executable='ndx-netd'):
    sock = root / (name + '.sock')
    sock.unlink(missing_ok=True)
    command = [out / executable, 'serve', '--socket', sock, '--uid', str(os.geteuid()),
               '--state', name + '.json']
    if not (root / 'url').exists():
        command.extend(['--bundle', 'active.bundle'])
    with running(command, root) as process:
        wait(process, sock.is_socket)
        yield sock, process


@contextmanager
def receiver(out, root, executable='receiver'):
    ready = root / 'ready'
    ready.unlink(missing_ok=True)
    with running([out / executable, 'serve'], root) as process:
        wait(process, ready.exists)
        yield process


def provision(out, root):
    subprocess.run([out / 'receiver', 'init', f'127.0.0.1:{port(socket.SOCK_DGRAM)}'],
                   cwd=root, check=True)


def duplicate(tcp, key):
    before = count(tcp)
    with ThreadPoolExecutor(4) as pool:
        replies = list(pool.map(lambda _: call(tcp, key), range(4)))
    after = count(tcp)
    print(key, "concurrent replies", replies, "effects/keys", before, "->", after)
    assert all(r[0] == 200 for r in replies)
    assert after == (before[0]+1, before[1]+1), "duplicate mutations"
    assert all(r == replies[0] for r in replies)


def exercise(binary, out, root):
    provision(out, root)
    fault = root / 'fault'
    with ExitStack() as apps:
        alice, bob = [apps.enter_context(server(binary, root, root / (n + '.sock')))[0]
                      for n in ['alice', 'bob']]
        with receiver(out, root), daemon(out, root), daemon(out, root, 'bob'):
            assert count(alice) == (0, 0)
            assert call(alice, 'shared') == call(alice, 'shared') == [200, '1']
            assert call(alice, 'shared', '{"x":1}')[0] == 409
            assert call(alice, 'shared', path='other')[0] == 409
            assert call(alice, 'shared') == [200, '1'] and count(alice) == (1, 1)
            assert call(bob, 'shared') == [200, '2'] and count(alice) == (2, 2)
            print("Two principals, identical ID, body/path conflicts 409, effects/keys", count(alice))
            duplicate(alice, 'concurrent')
            for index, mode in enumerate(['before', 'delay', 'drop'], start=4):
                fault.write_text(mode)
                result = call(alice, mode)
                fault.unlink()
                expected = index - (mode == 'before')
                print(mode, result, "effects/keys", count(alice))
                assert result[2:] == [True, False] and count(alice) == (expected, expected)
                if mode == 'delay':
                    assert result[0] == 'timeout'
                if mode != 'drop':
                    assert call(alice, mode) == [200, str(index)]
                    assert count(alice) == (index, index)
        # Reopen the same ledger and device identities after process death.
        with receiver(out, root), daemon(out, root):
            assert call(alice, 'drop') == [200, '6'] and count(alice) == (6, 6)
            print("Recovery after restart", count(alice))
            fault.write_text('no-dedup')
            try:
                duplicate(alice, 'broken')
            except AssertionError as err:
                assert str(err) == 'duplicate mutations' and count(alice) == (10, 7)
                print("Control rejected:", err)
            else:
                raise AssertionError("deduplication gate missed a broken receiver")


def run(suite, prepare=None):
    if not __debug__:
        raise SystemExit("Enable Python assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('binary', 'source', 'out'):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    binary, source, out = args.binary.resolve(), args.source.resolve(), args.out.resolve()
    with tempfile.TemporaryDirectory(prefix="c2-") as temp:
        root = Path(temp)
        build(source, out, root)
        if prepare:
            prepare(source, out, root)
        suite(binary, out, root)


if __name__ == '__main__':
    run(exercise)
