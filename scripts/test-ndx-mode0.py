#!/usr/bin/env python3
"""Qualify a feature-enabled PHC binary with both execution backends."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import http.client
import json
import os
from pathlib import Path
import runpy
import socket
import subprocess
import tempfile
import time

from validation_evidence import Supervision

PIN = "31830d2a8c6dd71a36ba8f0cb3e07c995ad0d195"
HERE = Path(__file__).resolve().parent
fastcgi_get = runpy.run_path(str(HERE / "test-supervised-worker.py"))["fastcgi_get"]
FIXTURES = HERE.parent / "crates/phc-ext/src/ndx/fixtures"


def build(source, out, root):
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=source, text=True).strip()

    revision = git("rev-parse", "HEAD")
    assert revision in (PIN, "75d1d3aeb3404dee1377c39d3d693fd1b57afc21")
    assert not git("status", "--porcelain", "--", "go.*", "cmd", "broker", "core",
                   "directory", "overlay", "internal", "enrollment", "relay")
    print("Broker revision", revision)
    module = (source / "go.mod").read_text().split()[1]
    helper = root / "provider.go"
    helper.write_text((HERE / "ndx-mode0.go.in").read_text().replace("MODULE/", module + "/"))
    out.mkdir(exist_ok=True)
    for name, path in [("ndx-netd", "./cmd/ndx-netd"), ("provider", helper)]:
        subprocess.run(["go", "build", "-mod=readonly", "-o", out / name, path],
                       cwd=source, env=dict(os.environ, CGO_ENABLED="0"), check=True)


def port(kind=socket.SOCK_STREAM):
    with socket.socket(type=kind) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


@contextmanager
def running(command, root):
    process = subprocess.Popen(command, cwd=root)
    try:
        yield process
    finally:
        process.terminate()
        try:
            process.wait(8)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
            raise


def wait(process, condition):
    end = time.monotonic() + 15
    while time.monotonic() < end:
        assert process.poll() is None, process.args[0]
        try:
            if condition():
                return
        except ConnectionRefusedError:
            pass
        time.sleep(.03)
    raise TimeoutError(process.args[0])


def request(tcp, path):
    conn = http.client.HTTPConnection("127.0.0.1", tcp, timeout=8)
    try:
        conn.request("GET", path)
        response = conn.getresponse()
        return response.status, response.read().decode()
    finally:
        conn.close()


def replay(sock, target):
    # Make a permitted C1 read, then repeat its nonce on the same live connection.
    conn = http.client.HTTPConnection("broker", timeout=5)
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(5)
        stream.connect(str(sock))
        conn.sock = stream
        conn.request("GET", "/broker/v1/identity")
        identity = conn.getresponse()
        nonce = identity.getheader("Ndx-Request-Id")
        assert identity.status == 200 and nonce and identity.read()
        call = json.loads((FIXTURES / "call.json").read_text())
        call["target_device_id"] = target
        for expected in [200, 403]:
            conn.request("POST", "/broker/v1/call", json.dumps(call),
                         {"Ndx-Request-Id": nonce, "Content-Type": "application/json"})
            result = conn.getresponse()
            data = result.read()
            assert result.status == expected
            if expected == 403:
                assert data.strip() == b"REPLAY"
    print("Single-use nonce accepted once, then rejected with 403 REPLAY")


def exercise(binary, root, sock, target, mode, group, revoked=False):
    tcp = port()
    fast = port()
    while fast == tcp:
        fast = port()
    app = root / "app"
    public = app / "public"
    public.mkdir(parents=True, exist_ok=True)
    boot = app / "boot-result"
    boot.unlink(missing_ok=True)
    preload = app / "preload"
    preload.mkdir(exist_ok=True)
    (preload / "side-effect.php").write_text(
        "<?php file_put_contents(__DIR__.'/ran','yes'); phc_ndx_call('lookup');")
    (app / "boot.php").write_text("""<?php
try { phc_ndx_call('lookup',['id'=>'boot']); }
catch(PhcNdxException $e){
 file_put_contents(__DIR__.'/boot-result',json_encode([$e->getCategory(),$e->isAmbiguous()]));
 unset($e);
}""")
    (public / "index.php").write_text("""<?php
set_time_limit(3600);
try {
 $f=new Fiber(function(){
   $r=phc_ndx_call(params:['id'=>$_GET['id']],operation:$_GET['op']);
   $c=curl_init('http://127.0.0.1:PORT/_phc/health');
   echo json_encode([$r['status'],$r['body'],$r['headers']['etag'],
     isset($r['headers']['set-cookie']),@curl_exec($c),@fsockopen('127.0.0.1',PORT),
     ini_set('phc.allow_proc_open','1'),@popen('echo hi','r'),@proc_open('echo hi',[],$pipes)]);
 });
 $f->start();
} catch(PhcNdxException $e) {
 echo json_encode([$e->getCategory(),$e->isAmbiguous(),$e->getWireCode()]);
}
""".replace("PORT", str(tcp)))
    config = app / "phc.toml"
    text = f"""
[server]
mode="{mode}"
workers=2
listen="127.0.0.1:{tcp}"
fastcgi_listen="127.0.0.1:{fast}"
document_root="public"
request_timeout_secs=3
request_log=false
{group.config if group else ''}
[worker]
bootstrap="boot.php"
preload=["preload"]
[sandbox]
allow_network=false
[ndx]
enabled=true
socket="{sock}"
expected_broker_uid={os.geteuid()}
timeout_ms=9000
max_response_bytes=4096
max_calls_per_request=1
"""
    for op, service in [("lookup", "inventory"), ("denied", "ungranted")]:
        text += f"""
[ndx.operations.{op}]
target_device_id="{target}"
service="{service}"
action="read"
method="GET"
consequence=1
path="/items/{{id}}"
"""
    config.write_text(text)

    def call(item, op="lookup"):
        status, data = request(tcp, f"/index.php?id={item}&op={op}")
        assert status == 200, (status, data)
        return json.loads(data)

    def read(item):
        actual = call(item)
        assert actual == [200, "/items/" + item, "version"] + [False] * 6, actual

    with running([binary, "serve", config], app) as process:
        wait(process, lambda: request(tcp, "/_phc/health")[0] == 200)
        if revoked:
            result = call("revoked")
            assert result[:2] == ["auth_denied", False], result
            print("Revoked provider", result)
            return
        if mode == "worker":
            assert not (preload / "ran").exists()
            assert json.loads(boot.read_text()) == ["policy", False]
        read("one")
        reply = fastcgi_get(fast, b"/index.php?id=fast&op=lookup")
        assert json.loads(reply.split(b"\r\n\r\n", 1)[1]) == [200, "/items/fast", "version"] + [False] * 6
        with ThreadPoolExecutor(max_workers=2) as pool:
            list(pool.map(read, ["parallel1", "parallel2", "parallel3", "parallel4"]))
        assert call("x", "missing") == ["policy", False, None]
        assert call("x", "denied") == ["auth_denied", False, "DENIED"]
        assert call("gzip") == ["protocol", False, None]
        assert call("large") == ["response_limit", False, None]
        print(mode, "supervised" if group else "threaded",
              "PASS HTTP, FastCGI, fiber, four overlapping reads, sandbox, headers, policy, denial, gzip, size")
        if group:
            def children():
                return group.pids(process.pid)
            before = children()
            assert len(before) == 2
            # Disconnect during the real provider's delayed response.
            with socket.create_connection(("127.0.0.1", tcp)) as client:
                client.sendall(b"GET /index.php?id=slow&op=lookup HTTP/1.1\r\nHost: localhost\r\n\r\n")
                wait(process, (root / "slow").exists)
            wait(process, lambda: bool(before - children()))
            for i in range(4):
                read(f"recovered{i}")
            assert len(children()) == 2 and children() != before
            print("Supervised cancellation, child retirement and recovery PASS")


def main():
    if not __debug__:
        raise SystemExit("Run with Python assertions enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("source", type=Path)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    binary, source, out = args.binary.resolve(), args.source.resolve(), args.out.resolve()
    group = Supervision()
    with tempfile.TemporaryDirectory(prefix="mode0-") as temp:
        root = Path(temp)
        build(source, out, root)
        sock = root / "broker.sock"

        def daemon(bundle, state="active"):
            return [out / "ndx-netd", "serve", "--socket", sock, "--uid", str(os.geteuid()),
                    "--state", state + ".json", "--bundle", bundle + ".bundle"]

        with running([out / "provider", FIXTURES, f"127.0.0.1:{port(socket.SOCK_DGRAM)}"], root) as provider:
            wait(provider, (root / "ready").exists)
            target = (root / "ready").read_text()
            expired = subprocess.run(daemon("expired", "expired"), cwd=root, timeout=5,
                                     stderr=subprocess.PIPE, text=True)
            assert expired.returncode and "STALE" in expired.stderr and not sock.exists()
            print("Go fixtures PASS, expired bundle rejected", expired.stderr.strip())
            with running(daemon("active"), root) as broker:
                wait(broker, sock.is_socket)
                replay(sock, target)
                for mode, cgroup in [("isolate", None), ("worker", None), ("worker", group)]:
                    exercise(binary, root, sock, target, mode, cgroup)
            with running(daemon("revoked"), root) as broker:
                wait(broker, sock.is_socket)
                exercise(binary, root, sock, target, "isolate", None, True)


if __name__ == "__main__":
    main()
