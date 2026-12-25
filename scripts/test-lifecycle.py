#!/usr/bin/env python3
"""Exercise accepted HTTP/FastCGI work, process exit and persistent data across restart."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import json
import os
from pathlib import Path
import runpy
import socket
import subprocess
import tempfile
import time


protocol = runpy.run_path(str(Path(__file__).with_name("test-supervised-worker.py")))
request = protocol["request"]
fastcgi_get = protocol["fastcgi_get"]
eventually = protocol["eventually"]
GRACE = 3


def require(condition, detail):
    if not condition:
        raise AssertionError(detail)


def rejected(control):
    try:
        control()
    except AssertionError:
        return
    raise AssertionError("known-bad control passed")


def check_exit(status, failure):
    require(status == (1 if failure else 0), f"unexpected status {status} for {failure}")


def exercise(command, fault):
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        public = root / "public"
        public.mkdir()
        with socket.socket() as http, socket.socket() as fcgi:
            for sock in (http, fcgi):
                sock.bind(("127.0.0.1", 0))
            port = http.getsockname()[1]
            fast = fcgi.getsockname()[1]
        base = f"http://127.0.0.1:{port}"
        (root / "phc.toml").write_text(f'''[http]
listen = "127.0.0.1:{port}"
fastcgi_listen = "127.0.0.1:{fast}"
document_root = "public"
shutdown_grace_secs = {GRACE}
[runtime]
workers = 2
[php.session]
save_path = "sessions"
''')
        for name in ("http", "fcgi"):
            (public / f"{name}.php").write_text(
                f"<?php file_put_contents(__DIR__.'/../{name}', 'committed'); "
                "usleep(450000); echo 'drained';")
        (public / "check.php").write_text(
            "<?php echo file_get_contents(__DIR__.'/../http'), file_get_contents(__DIR__.'/../fcgi');")

        @contextmanager
        def server(mode):
            env = dict(os.environ, PHC_LIFECYCLE_TEST=mode)
            proc = subprocess.Popen(command, cwd=root, env=env, stderr=subprocess.PIPE)
            try:
                eventually(lambda: json.loads(request(base + "/_phc/health")[1])["status"] == "ok")
                yield proc
            finally:
                if proc.poll() is None:
                    proc.kill()
                proc.wait(timeout=5)
                diagnostics = proc.stderr.read().decode(errors="replace")
                proc.stderr.close()
                print(diagnostics, flush=True)
                if mode == "pool":
                    require("PHP worker join failed" in diagnostics, "join failure missing")
                if mode == "listener":
                    require("listener exited unexpectedly" in diagnostics, "listener failure missing")

        with server(fault) as proc, ThreadPoolExecutor(max_workers=2) as executor:
            a = executor.submit(request, base + "/http.php")
            b = executor.submit(fastcgi_get, fast, b"/fcgi.php")
            eventually(lambda: all((root / name).exists() for name in ("http", "fcgi")))
            start = time.monotonic()
            if fault == "listener":
                (root / "exit-listener").touch()
            else:
                proc.terminate()
            require(a.result(timeout=GRACE) == (200, b"drained"), "HTTP did not drain")
            require(b.result(timeout=GRACE).endswith(b"drained"), "FastCGI did not drain")
            check_exit(proc.wait(timeout=GRACE), fault)
            require(time.monotonic() - start < GRACE, "shutdown exceeded grace")
            if fault:
                rejected(lambda: check_exit(0, fault))

        def recovered():
            try:
                require(request(base + "/check.php") == (200, b"committedcommitted"),
                        "HTTP committed data missing")
                require(fastcgi_get(fast, b"/check.php").endswith(b"committedcommitted"),
                        "FastCGI committed data missing")
            except OSError as error:
                raise AssertionError("no restart") from error

        rejected(recovered)
        with server("") as replacement:
            recovered()
            replacement.terminate()
            check_exit(replacement.wait(timeout=GRACE), "")
        print(f"PASS {fault or 'clean'} drain, exit and restart", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    flags = parser.add_mutually_exclusive_group(required=True)
    flags.add_argument("--phc", type=Path)
    flags.add_argument("--test-exe", type=Path)
    args = parser.parse_args()
    if args.phc:
        exercise([args.phc.resolve(), "serve", "."], "")
    else:
        for scenario in ("", "listener", "pool"):
            exercise([args.test_exe.resolve(), "--nocapture", "--exact",
                      "pool::tests::server_lifecycle"], scenario)
