#!/usr/bin/env python3
"""Measure warm b1_autoload on one persistent HTTP connection per mode."""
import argparse
from http.client import HTTPConnection
import json
from pathlib import Path
import runpy
import socket
import statistics
import subprocess
import tempfile
import time


def request(conn, path):
    conn.request("GET", path)
    response = conn.getresponse()
    body = response.read()
    assert response.status == 200, (response.status, body)
    return body


def counters(conn):
    parsed = dict(line.rsplit(" ", 1) for line in request(conn, "/_phc/metrics").decode().splitlines()
                  if line and not line.startswith("#"))
    return [int(parsed[k]) for k in ('phc_sandbox_fs_ops_total{op="stat"}',
                                    'phc_sandbox_fs_ops_total{op="open"}',
                                    'phc_script_compilations_total', 'phc_function_compile_attempts_total')]


def run(binary, root, policy, ttl, preload, count):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    files = [f"public/Example/Item{i}.php" for i in range(200)] if preload else []
    config = root / "phc.toml"
    config.write_text(f"""[http]
listen="127.0.0.1:{port}"
document_root="public"
request_log=false
[runtime]
workers=1
[code]
validation="{policy}"
revalidate_ms={ttl}
preload={json.dumps(files)}
""")
    server = subprocess.Popen([binary, "serve", config], cwd=root)
    try:
        conn = HTTPConnection("127.0.0.1", port, timeout=10)
        for _ in range(500):
            try:
                conn.connect()
                break
            except ConnectionRefusedError:
                assert server.poll() is None
                time.sleep(.01)
        for _ in range(5):
            assert request(conn, "/b1_autoload.php") == b"19900\n"
        before = counters(conn)
        samples = []
        for _ in range(count):
            start = time.perf_counter_ns()
            body = request(conn, "/b1_autoload.php")
            samples.append((time.perf_counter_ns() - start) / 1e6)
            assert body == b"19900\n", body
        delta = [(a-b)/count for a, b in zip(counters(conn), before)]
        conn.close()
        assert delta[2:] == [0, 0], delta
        if policy == "immutable":
            assert delta[:2] == [0, 0], delta
        return [statistics.median(samples), *delta]
    finally:
        server.terminate()
        server.wait(timeout=15)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--requests", type=int, default=31)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        runpy.run_path(str(Path(__file__).with_name("bench-p27-sso.py")))["fixtures"](root / "public")
        # Exercise settled file stamps and keep each TTL sample inside its validity window.
        time.sleep(2.1)
        modes = [("checked", 0, False), ("checked", 2000, False),
                 ("immutable", 0, False), ("immutable", 0, True)]
        print("validation ttl preload median_ms stats opens units functions")
        for batch in range(5):
            for mode in modes[batch % 4:] + modes[:batch % 4]:
                print(*mode, *run(args.binary.resolve(), root, *mode, args.requests), flush=True)
