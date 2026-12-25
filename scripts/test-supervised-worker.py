#!/usr/bin/env python3
"""Qualify supervised workers on Linux, OpenBSD and macOS."""

import argparse
import hashlib
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import signal
import shutil
import socket
import struct
import subprocess
import tempfile
import time
import urllib.error
import urllib.request

from validation_evidence import DARWIN, PROCESS_GROUPS, Evidence, Supervision


def request(url, data=None, headers=None):
    req = urllib.request.Request(url, data=data, headers=headers or {})
    try:
        with urllib.request.urlopen(req, timeout=7) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


def fastcgi_get(port, path, extra=()):
    def record(kind, payload=b""):
        return struct.pack("!BBHHBB", 1, kind, 1, len(payload), 0, 0) + payload

    params = b"".join(bytes([len(key), len(value)]) + key + value for key, value in (
        (b"REQUEST_METHOD", b"GET"),
        (b"REQUEST_URI", path),
        (b"SCRIPT_FILENAME", b"/ignored.php"),
        (b"SERVER_PROTOCOL", b"HTTP/1.1"),
        *extra,
    ))
    with socket.create_connection(("127.0.0.1", port), timeout=5) as sock:
        sock.sendall(record(1, struct.pack("!HB5x", 1, 0)) + record(4, params) + record(4) + record(5))
        with sock.makefile("rb") as stream:
            response = bytearray()
            while True:
                version, kind, req_id, size, padding, _ = struct.unpack("!BBHHBB", stream.read(8))
                assert version == 1 and req_id == 1
                content = stream.read(size)
                assert len(content) == size and len(stream.read(padding)) == padding
                if kind == 3:
                    assert content == bytes(8)
                    return bytes(response)
                assert kind == 6
                response.extend(content)


def eventually(fn, seconds=5):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            result = fn()
            if result:
                return result
        except (OSError, urllib.error.URLError):
            pass
        time.sleep(0.02)
    raise AssertionError("condition did not become true")


def absent(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return True
    return False


def exercise(root, binary, group, evidence, workers, immutable):
    public = root / "public"
    public.mkdir()
    (root / "uploads").mkdir()
    (public / "drain.php").write_text("""<?php
file_put_contents(__DIR__ . '/draining', getmypid());
usleep(400000); echo 'drained';
""")
    code = ""
    if immutable:
        code = '[code]\nvalidation="immutable"\npreload=["pre.php"]'
        (root / "pre.php").write_text("<?php function worker_id(){return getmypid();}")
        (public / "id.php").write_text("<?php echo worker_id();")
    else:
        (public / "id.php").write_text("<?php echo getmypid();")
    (public / "forms.php").write_text("""<?php
echo $_POST['v'][0], ':', $_FILES['f']['name'], ':';
echo file_get_contents($_FILES['f']['tmp_name']);
""")
    (public / "session.php").write_text("""<?php
session_start(); echo $_SESSION['value'] ?? 'new';
$_SESSION['value'] = 'stored';
""")
    (public / "blocked.php").write_text("""<?php
session_start();
$_SESSION['value'] = 'unfinished';
if (is_uploaded_file($_FILES['f']['tmp_name'])) {
    file_put_contents(__DIR__ . '/started', getmypid());
}
while (true) { usleep(10000); }
""")
    # A sampled threshold can miss a spike between polls. Keep all 160 MiB
    # resident across several samples, still well below the request deadline.
    hold = "usleep(500000);" if DARWIN else ""
    (public / "oom.php").write_text("""<?php
for ($i = 0; $i < 20; $i++) { $chunks[] = str_repeat('x', 8 * 1024 * 1024); }
%s
echo 'unexpected';
""" % hold)
    (public / "encoded.php").write_text(
        "<?php echo $_POST['v'][0], ':', file_get_contents('php://input');")
    (public / "raw.php").write_text("<?php echo file_get_contents('php://input');")

    if PROCESS_GROUPS:
        # This disposable fixture alone permits a subprocess. The shell
        # observes the limits inherited from PHP, then remains in its group.
        (public / "crash.php").write_text("""<?php
$p = popen('ulimit -Sd; ulimit -Hd; echo $$; exec /bin/sleep 20', 'r');
file_put_contents(__DIR__.'/child', getmypid()." ".fgets($p).fgets($p).fgets($p));
while (true) { usleep(10000); }
""")

    with socket.socket() as http, socket.socket() as fcgi:
        http.bind(("127.0.0.1", 0))
        fcgi.bind(("127.0.0.1", 0))
        port = http.getsockname()[1]
        fastcgi_port = fcgi.getsockname()[1]
    base = f"http://127.0.0.1:{port}"
    config = root / "phc.toml"
    config.write_text(f"""
[http]
listen = "127.0.0.1:{port}"
fastcgi_listen = "127.0.0.1:{fastcgi_port}"
document_root = "public"
upload_tmp_dir = "uploads"
[runtime]
workers = {workers}
{group.config}
memory_mb = 64
[php.session]
save_path = "sessions"
[limits]
request_timeout_secs = 3
request_memory_mb = 256
[sandbox]
allow_proc_open = {str(PROCESS_GROUPS).lower()}
{code}
""")

    installed_binary = root / "phc-installed"
    shutil.copy2(binary, installed_binary)
    with (root / "server.log").open("w+b") as log:
        server = subprocess.Popen([installed_binary, "serve", config], stdout=log, stderr=log)
        try:
            def metrics(name):
                status, body = request(base + "/_phc/metrics")
                assert status == 200
                prefix = "phc_supervised_worker_" + name + "{"
                return [int(line.rsplit(" ", 1)[1]) for line in body.decode().splitlines()
                        if line.startswith(prefix)]

            def worker_pid():
                status, body = request(base + "/id.php")
                return int(body) if status == 200 else None

            evidence.mark("http_startup")
            eventually(worker_pid)
            if immutable:
                # Even after a child is killed, only the original sources may run.
                (public / "id.php").write_text("<?php echo 'changed';")
                (root / "pre.php").unlink()
                (public / "new.php").write_text("<?php echo 'unverified';")
                assert request(base + "/new.php")[0] == 404
            leaves = [] if PROCESS_GROUPS else sorted(group.cgroup.glob("phc-worker-*"))
            if PROCESS_GROUPS:
                for name in ("memory_bytes", "memory_peak_bytes", "oom_kills_total", "populated"):
                    assert not metrics(name)
            else:
                assert len(leaves) == workers
            assert all(int((leaf / "memory.max").read_text()) == 64 * 1024 * 1024 for leaf in leaves)
            assert metrics("memory_limit_bytes") == [64 * 1024 * 1024] * workers
            assert metrics("replacements_total") == [0] * workers
            for name in ("executions", "compiles", "ipc_bytes", "ipc_transfer_nanoseconds",
                         "ipc_roundtrip_nanoseconds"):
                values = metrics(name + "_total")
                assert len(values) == workers and sum(values) > 0, (name, values)
            if not immutable:
                assert sum(metrics("source_stats_total")) > 0

            def live_pids():
                return group.pids(server.pid)

            starting_pids = live_pids()
            assert len(starting_pids) == workers and server.pid not in starting_pids
            head, body = fastcgi_get(fastcgi_port, b"/id.php").split(b"\r\n\r\n", 1)
            assert head.startswith(b"Status: 200") and int(body) in starting_pids
            evidence.mark("fastcgi_routing", worker_pid=int(body))

            def replace(old_pids):
                def healthy():
                    pid = worker_pid()
                    live = live_pids()
                    if pid in live and len(live) == workers and len(old_pids & live) == workers - 1:
                        return live - old_pids
                    return None

                replacement, = eventually(healthy)
                return replacement
            with urllib.request.urlopen(base + "/session.php", timeout=7) as session:
                assert session.read() == b"new"
                cookie = session.headers["Set-Cookie"].split(";", 1)[0]
            session_headers = {"Cookie": cookie}
            assert request(base + "/session.php", headers=session_headers) == (200, b"stored")

            headers = {"Content-Type": "multipart/form-data; boundary=phc-test"}
            multipart = (
                b'--phc-test\r\nContent-Disposition: form-data; name="v[0]"\r\n\r\nvalue\r\n'
                b'--phc-test\r\nContent-Disposition: form-data; name="f"; filename="data.bin"\r\n'
                b'Content-Type: application/octet-stream\r\n\r\n\x00\xffdata\r\n--phc-test--\r\n'
            )
            assert request(base + "/forms.php", multipart, headers) == (200, b"value:data.bin:\x00\xffdata")
            assert request(base + "/raw.php", b"\x00\xff", {"Content-Type": "application/octet-stream"}) == (
                200, b"\x00\xff")

            encoded = b"v%5B%5D=one+two&v[]=three"
            assert request(base + "/encoded.php", encoded) == (200, b"one two:" + encoded)
            status, samples = request(base + "/_phc/metrics")
            assert status == 200
            for stage in ("body_read", "queue", "materialize", "execution"):
                key = f'phc_stage_seconds_count{{stage="{stage}"}} '.encode()
                assert any(line.startswith(key) and int(line[len(key):]) > 0
                           for line in samples.splitlines())
            evidence.mark("form_transport_and_stages")

            evidence.mark("deadline_start", worker_pids=sorted(starting_pids))
            start = time.monotonic()
            with ThreadPoolExecutor() as executor:
                pending = executor.submit(request, base + "/blocked.php", multipart, headers | session_headers)
                marker = public / "started"
                seen = eventually(lambda: marker.read_bytes() if marker.exists() else None)
                worker = int(seen)
                assert worker in starting_pids
                os.kill(worker, signal.SIGSTOP)
                assert request(base + "/_phc/health")[0] == 200
                if not PROCESS_GROUPS:
                    assert metrics("populated") == [1] * workers
                if workers > 1:
                    assert worker_pid() in starting_pids - {worker}
                    assert not pending.done()
                    evidence.mark("parallel_service", blocked_worker_pid=worker)
                assert list((root / "uploads").glob("*/*"))
                assert pending.result()[0] == 504
                evidence.mark("deadline_response", status=504, seconds=round(time.monotonic() - start, 3))

            if not PROCESS_GROUPS:
                installed_binary.unlink()
            replacement = replace(starting_pids)
            assert absent(worker), "deadline worker still present"
            assert sum(metrics("replacements_total")) == 1
            assert sum(metrics("reaps_total")) == 1
            assert not list((root / "uploads").glob("*/*"))
            assert request(base + "/session.php", headers=session_headers) == (200, b"stored")
            print("Timeout returned 504, worker reaped, upload cleaned, and session recovered.")

            def oom_count():
                return sum(int(dict(line.split() for line in (leaf / "memory.events").read_text().splitlines())["oom_kill"])
                           for leaf in leaves)

            evidence.mark("deadline_recovered", worker_pid=replacement, seconds=round(time.monotonic() - start, 3))
            before_pids = live_pids()
            before = None if PROCESS_GROUPS else oom_count()
            evidence.mark("oom_start", oom_kills=before)
            assert request(base + "/oom.php")[0] == 500
            after = None if PROCESS_GROUPS else oom_count()
            if DARWIN:
                assert b"RSS exceeded threshold" in (root / "server.log").read_bytes()
            elif PROCESS_GROUPS:
                assert b"memory allocation" in (root / "server.log").read_bytes()
            else:
                assert after > before
            evidence.mark("oom_response", status=500, oom_kills=after)
            after_oom = replace(before_pids)
            assert sum(metrics("replacements_total")) == 2
            if not PROCESS_GROUPS:
                assert sum(metrics("oom_kills_total")) == after
                assert max(metrics("memory_peak_bytes")) >= 60 * 1024 * 1024
            assert request(base + "/session.php", headers=session_headers) == (200, b"stored")
            evidence.mark("oom_recovered", worker_pid=after_oom)
            print("Worker memory ceiling returned 500 and the replacement served the next request.")
            if PROCESS_GROUPS:
                before_crash = live_pids()
                with ThreadPoolExecutor(1) as executor:
                    pending = executor.submit(request, base + "/crash.php")
                    data = eventually(lambda: (public / "child").read_text())
                    leader, soft, hard, child = data.split()
                    leader, child = int(leader), int(child)
                    assert leader in before_crash and os.getpgid(child) == leader
                    if not DARWIN:
                        assert int(soft) == int(hard) == 64 * 1024
                    os.kill(leader, signal.SIGKILL)
                    assert pending.result()[0] == 500
                    eventually(lambda: absent(child))
                replace(before_crash)
                assert sum(metrics("replacements_total")) == 3
                print("Verified", "RSS watchdog" if DARWIN else "64 MiB soft/hard RLIMIT_DATA", "and crash group teardown and recovery.")
            final_pids = live_pids()
            with ThreadPoolExecutor(1) as executor:
                pending = executor.submit(request, base + "/drain.php")
                eventually((public / "draining").exists)
                server.terminate()
                assert pending.result() == (200, b"drained")
            assert server.wait(timeout=7) == 0
            assert len(final_pids) == workers and all(map(absent, final_pids))
            print("Shutdown drained accepted work and reaped all workers.")
        except BaseException:
            log.seek(0)
            print(log.read().decode(errors="replace"), end="")
            raise
        finally:
            server.terminate()
            try:
                server.wait(timeout=10)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait(timeout=5)
        assert server.returncode == 0
        if not PROCESS_GROUPS:
            assert not list(group.cgroup.glob("phc-worker-*"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--evidence", type=Path, help="Append and sync validation events to a new JSONL file")
    parser.add_argument("--workers", type=int, choices=(1, 2), default=1)
    parser.add_argument("--immutable", action="store_true")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    with Evidence(args.evidence, "supervised-http") as evidence:
        if args.evidence:
            with binary.open("rb") as artifact:
                digest = hashlib.sha256()
                for chunk in iter(lambda: artifact.read(1024 * 1024), b""):
                    digest.update(chunk)
                evidence.mark("artifact", sha256=digest.hexdigest(), workers=args.workers)
        group = Supervision()
        evidence.group = group.cgroup
        with tempfile.TemporaryDirectory(prefix="phc-supervised-") as temp:
            exercise(Path(temp), binary, group, evidence, args.workers, args.immutable)
        evidence.mark("pass")


if __name__ == "__main__":
    main()
