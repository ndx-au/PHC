"""Exercise real PHC listeners with the pinned PNX1 vectors."""
import base64
import http.client
import json
import os
from pathlib import Path
import socket
import struct
import subprocess
import sys
import tempfile
import time

from ndx_c2 import mode0, port, request, running, wait
from validation_evidence import Supervision

PHP = """<?php
$p=phc_ndx_peer();
if ($p === null) {
    echo json_encode([$p, isset($_SERVER['PHC_NDX_DEVICE_ID']), isset($_SERVER['HTTP_X_NDX_DEVICE_ID'])]);
    return;
}
if ($_SERVER['REQUEST_URI']==='/slow') {
    file_put_contents(__DIR__.'/../started','1');
    for ($i=0;$i<300;$i++) { usleep(10000); }
    file_put_contents(__DIR__.'/../finished','1');
}
if ($_SERVER['REQUEST_URI']==='/drain') {
    file_put_contents(__DIR__.'/../draining','1');
    usleep(200000);
}
foreach ($p as $key=>$value) {
    if ($_SERVER['PHC_NDX_'.strtoupper($key)] !== (string)$value) { echo 'bad projection'; return; }
}
$_SERVER['PHC_NDX_DEVICE_ID']='ndi:forged';
$p['device_id']='ndi:forged';
$f=new Fiber(function(){echo json_encode([phc_ndx_peer(),$_SERVER['SCRIPT_NAME'],
    $_SERVER['REQUEST_URI'],isset($_SERVER['REMOTE_ADDR']),isset($_SERVER['PATH_INFO'])]);});
$f->start();
"""

VECTORS = json.loads((mode0['FIXTURES'] / 'frames.json').read_text())


def frame(path, vector='c1', budget=2000, **fields):
    raw = base64.b64decode(next(v['frame_base64'] for v in VECTORS if v['name'] == vector))
    length, = struct.unpack('!I', raw[4:8])
    meta = json.loads(raw[8:8+length])
    meta['remaining_ms'] = budget
    meta['request'].update(path=path, **fields)
    payload = json.dumps(meta).encode()
    return b'PNX1' + struct.pack('!I', len(payload)) + payload + raw[8+length:]


def send(path, data):
    sock = socket.socket(socket.AF_UNIX)
    sock.settimeout(5)
    sock.connect(str(path))
    sock.sendall(data)
    return sock


def receive(sock):
    with sock.makefile('rb') as f:
        assert f.read(4) == b'PNX1'
        meta = json.loads(f.read(struct.unpack('!I', f.read(4))[0]))
        size, = struct.unpack('!Q', f.read(8))
        data = f.read(size)
        assert len(data) == size and f.read(1) == b''
        return meta['status'], data


def exercise(binary, root, group):
    public = root / 'public'
    public.mkdir()
    (public / 'index.php').write_text(PHP)
    (public / 'shadow.php').write_text("<?php echo 'hijacked';")
    (public / 'asset').write_text('static')
    (public / 'dir').mkdir()
    (root / 'boot.php').write_text("""<?php
if (phc_ndx_peer() !== null) { throw new Exception('bootstrap authority'); }
file_put_contents(__DIR__.'/booted','null');
""")
    tcp, fcgi = port(), port()
    path = root / 'in.sock'
    config = root / 'phc.toml'
    text = f"""[server]
document_root="public"
mode="worker"
workers=1
listen="127.0.0.1:{tcp}"
fastcgi_listen="127.0.0.1:{fcgi}"
{group.config if group else ''}
[worker]
bootstrap="boot.php"
[ndx.ingress]
enabled=true
socket="{path}"
expected_adapter_uid={os.geteuid()}
"""
    for i, uri in enumerate(['/shadow.php', '/slow', '/drain', '/asset', '/jobs/1']):
        write = uri == '/jobs/1'
        text += f"""[ndx.ingress.services.route{i}]
service="{'jobs' if write else 'inventory'}"
action="{'invoke' if write else 'read'}"
method="{'POST' if write else 'GET'}"
consequence={2 if write else 1}
path="{uri}"
handler="index.php"
"""
    for invalid in ['../boot.php', 'asset', 'index.php/extra.php', '/index.php']:
        config.write_text(text.replace('handler="index.php"', f'handler="{invalid}"'))
        result = subprocess.run([binary, 'serve', config], capture_output=True, timeout=5)
        assert result.returncode and b'invalid or duplicate ingress binding' in result.stderr
    # Send a valid request from the real UID while requiring a different UID.
    config.write_text(text.replace(f'expected_adapter_uid={os.geteuid()}',
                                   f'expected_adapter_uid={os.geteuid() ^ 1}'))
    with running([binary, 'serve', config], root) as process:
        wait(process, path.is_socket)
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(3)
            client.connect(str(path))
            try:
                client.sendall(frame('/slow'))
                assert client.recv(1) == b''
            except (ConnectionResetError, BrokenPipeError):
                pass
        assert not (root / 'started').exists() and process.poll() is None
        print('PASS wrong adapter UID rejected before dispatch')
    assert process.returncode == 0 and not path.exists()
    config.write_text(text)
    with running([binary, 'serve', config], root) as process:
        wait(process, lambda: request(tcp, '/_phc/health')[0] == 200)
        assert (root / 'booted').read_text() == 'null'
        conn = http.client.HTTPConnection('127.0.0.1', tcp, timeout=5)
        conn.request('GET', '/index.php', headers={'X-Ndx-Device-Id': 'fake', 'PHC_NDX_DEVICE_ID': 'fake'})
        assert json.loads(conn.getresponse().read()) == [None, False, False]
        conn.close()
        data = mode0['fastcgi_get'](fcgi, b'/index.php', (
            (b'HTTP_X_NDX_DEVICE_ID', b'fake'), (b'PHC_NDX_DEVICE_ID', b'fake')))
        assert data.endswith(b'[null,false,false]'), data
        print('PASS HTTP/FastCGI spoofing, bootstrap and invalid handlers')

        def check(uri, vector='c1'):
            with send(path, frame(uri, vector)) as sock:
                status, data = receive(sock)
            assert status == 200, (status, data)
            peer, script, actual, remote, info = json.loads(data)
            assert (script, actual, remote, info) == ('/index.php', uri, False, False)
            assert peer['device_id'] == 'ndi:aeaqcaibaeaqcaibaeaqcaibaeaqcaibaeaqcaibaeaqcaibaeaq'
            assert peer['generation'] == str(2**64 - 1)
            assert peer.get('operation_id') == ('job:1' if vector == 'c2' else None)

        check('/shadow.php')
        check('/asset')
        check('/jobs/1', 'c2')
        for uri in ['/_phc/metrics', '/_phc/health', '/dir', '/shadow.php/extra', '/index.php', '/jobs/1']:
            with send(path, frame(uri)) as sock:
                assert receive(sock)[0] == 404
        for data in [frame('/slow') + b'!', frame('/slow', script='index.php'),
                     frame('/slow', headers={'x-ndx-device-id': ['fake']})]:
            with send(path, data) as sock:
                try:
                    assert sock.recv(1) == b""
                except ConnectionResetError:
                    pass  # Rejection before the declared body has been consumed.
        assert not (root / 'started').exists()
        print('PASS fixed handler, shadow files, fiber and immutable peer, denied ops, PATH_INFO, method and malformed frames')
        for budget in [2000, 2000, 2000, 150]:
            started = root / 'started'
            started.unlink(missing_ok=True)
            with send(path, frame('/slow', budget=budget)) as sock:
                wait(process, started.exists)
                if budget == 150:
                    # Either the VM reports its own execution limit first or
                    # the outer dispatch timer closes the stream.
                    if sock.recv(1, socket.MSG_PEEK):
                        assert receive(sock)[0] in (500, 504)
                else:
                    sock.shutdown(socket.SHUT_WR)
                    assert sock.recv(1) == b''
            begin = time.monotonic()
            check('/shadow.php')
            assert time.monotonic() - begin < 2 and not (root / 'finished').exists()
        metrics = request(tcp, '/_phc/metrics')[1]
        assert 'phc_ndx_ingress_disconnects_total 3\n' in metrics
        assert any(f'phc_ndx_ingress_rejections_total {n}\n' in metrics for n in [9, 10]), metrics
        print('PASS 3 disconnects, short budget, immediate worker reuse and metrics')
        with send(path, frame('/drain')) as sock:
            wait(process, (root / 'draining').exists)
            process.terminate()
            assert receive(sock)[0] == 200
        assert process.wait(7) == 0 and not path.exists()
        print('PASS graceful drain, response EOF and socket cleanup')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    binary = Path(sys.argv[1]).resolve()
    assert subprocess.check_output([binary, 'run', '-r', 'echo json_encode(phc_ndx_peer());']) == b'null'
    print('PASS CLI')
    backends = [b.strip() for b in os.environ.get('PHC_NDX_BACKENDS', 'threaded,supervised').split(',') if b.strip()]
    assert backends and set(backends) <= {'threaded', 'supervised'}, backends
    for backend in backends:
        print(backend)
        with tempfile.TemporaryDirectory() as scratch:
            exercise(binary, Path(scratch), Supervision() if backend == 'supervised' else None)
