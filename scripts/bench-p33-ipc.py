#!/usr/bin/env python3
"""Matched 1 MiB binary HTTP round trips in a delegated Linux scope."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPConnection
from pathlib import Path
import socket
from statistics import median
import subprocess
import tempfile
import time

from validation_evidence import Supervision

PAYLOAD = bytes(range(256)) * 4096
CLIENTS = 4


def measure(binary, root, runtime, requests):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    config = root / "phc.toml"
    config.write_text(f'''[http]
listen = "127.0.0.1:{port}"
document_root = "public"
[runtime]
workers = {CLIENTS}
{runtime}
''')
    connections = [HTTPConnection("127.0.0.1", port, timeout=10) for _ in range(CLIENTS)]

    def batch(conn, count):
        for _ in range(count):
            conn.request("POST", "/echo.php", PAYLOAD, {"Content-Type": "application/octet-stream"})
            response = conn.getresponse()
            if response.status != 200 or response.read() != PAYLOAD:
                raise RuntimeError(f"invalid echo, HTTP {response.status}")

    server = subprocess.Popen([binary, "serve", config])
    try:
        for _ in range(500):
            if server.poll() is not None:
                raise RuntimeError("startup failed")
            try:
                connections[0].connect()
                break
            except ConnectionRefusedError:
                time.sleep(.02)
        with ThreadPoolExecutor(CLIENTS) as pool:
            list(pool.map(batch, connections, [10] * CLIENTS))
            start = time.monotonic()
            list(pool.map(batch, connections, [requests] * CLIENTS))
            return requests * CLIENTS / (time.monotonic() - start)
    finally:
        for conn in connections:
            conn.close()
        server.terminate()
        if server.wait(timeout=12):
            raise RuntimeError("server did not drain cleanly")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--requests", type=int, default=200, help="per client per run")
    args = parser.parse_args()
    runtime = {"threads": "", "supervised": Supervision().config + "\nmemory_mb = 96"}
    samples = {name: [] for name in runtime}
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        (root / "public").mkdir()
        (root / "public/echo.php").write_text("<?php echo file_get_contents('php://input');")
        for n in range(args.runs):
            for name in (reversed(runtime) if n % 2 else runtime):
                rps = measure(args.binary.resolve(), root, runtime[name], args.requests)
                print(name, round(rps, 2), flush=True)
                samples[name].append(rps)
    rates = {k: median(v) for k, v in samples.items()}
    penalty = 100 * (1 - rates["supervised"] / rates["threads"])
    print("median RPS", rates, f"throughput penalty {penalty:.2f}%")


if __name__ == "__main__":
    main()
