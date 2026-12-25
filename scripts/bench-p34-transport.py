#!/usr/bin/env python3
"""Forward real PHC broker calls through a loopback test adapter to PHC ingress."""
import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from http.client import parse_headers
import json
import os
from pathlib import Path
import runpy
import socket
import statistics
import struct
import tempfile
from time import perf_counter_ns as now

from ndx_c2 import mode0, port, request, running, wait

identity = (mode0["FIXTURES"] / "identity.json").read_bytes()
vector = runpy.run_path(str(Path(__file__).with_name("test-ndx-ingress.py")))["frame"]("/inventory")
metadata = json.loads(vector[8:-8])


def forward(path):
    start = now()
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(5)
        client.connect(str(path))
        connected = now()
        payload = json.dumps(metadata).encode()
        client.sendall(b"PNX1" + struct.pack("!I", len(payload)) + payload + bytes(8))
        sent = now()
        with client.makefile("rb") as stream:
            raw = stream.read()  # One response and EOF per connection.
        received = now()
        magic, size = struct.unpack("!4sI", raw[:8])
        status = json.loads(raw[8:8+size])["status"]
        length, = struct.unpack("!Q", raw[8+size:16+size])
        body = raw[16+size:]
        assert magic == b"PNX1" and status == 200 and length == len(body) and body == b"ok"
        end = now()
        return body, (connected-start, sent-connected, received-sent, end-received, end-start)


def broker(listener, path, count):
    samples = []
    for i in range(count):
        conn, _ = listener.accept()
        conn.settimeout(5)
        with conn, conn.makefile("rb") as stream:
            assert stream.readline().startswith(b"GET ")
            parse_headers(stream)
            nonce = f"sample{i}"
            conn.sendall(f"HTTP/1.1 200 OK\r\nNdx-Request-Id: {nonce}\r\nContent-Length: {len(identity)}\r\n\r\n".encode() + identity)
            assert stream.readline().startswith(b"POST ")
            headers = parse_headers(stream)
            assert headers["Ndx-Request-Id"] == nonce
            call = json.loads(stream.read(int(headers["Content-Length"])))
            assert call["path"] == "/inventory"
            body, timing = forward(path)
            samples.append(timing)
            data = json.dumps(dict(status=200, headers={}, body=base64.b64encode(body).decode())).encode()
            conn.sendall(f"HTTP/1.1 200 OK\r\nContent-Length: {len(data)}\r\n\r\n".encode() + data)
    return samples


def metrics(tcp):
    status, text = request(tcp, "/_phc/metrics")
    assert status == 200
    return {k: float(v) for k, v in (line.rsplit(" ", 1) for line in text.splitlines()
                                    if line and not line.startswith("#"))}


def run(binary, root, count):
    with ExitStack() as stack:
        path = root / "in.sock"
        sock = root / "broker"
        listener = stack.enter_context(socket.socket(socket.AF_UNIX))
        listener.bind(str(sock))
        listener.listen()
        listener.settimeout(8)
        ports = []
        for name, php, config in [
            ("handler", "echo 'ok';", f"""
[ndx.ingress]
enabled=true
socket="{path}"
expected_adapter_uid={os.geteuid()}
[ndx.ingress.services.lookup]
handler="index.php"
"""),
            ("caller", "echo phc_ndx_call('lookup', [])['body'];", f"""
[ndx]
enabled=true
socket="{sock}"
expected_broker_uid={os.geteuid()}
timeout_ms=5000
max_response_bytes=4096
max_calls_per_request=1
[ndx.operations.lookup]
target_device_id="{json.loads(identity)['device_id']}"
"""),
        ]:
            tcp = port()
            ports.append(tcp)
            app = root / name
            (app / "public").mkdir(parents=True)
            (app / "public/index.php").write_text("<?php " + php)
            (app / "phc.toml").write_text(f"""[http]
listen="127.0.0.1:{tcp}"
document_root="public"
request_log=false
[runtime]
workers=1
{config}
service="inventory"
action="read"
method="GET"
consequence=1
path="/inventory"
""")
            proc = stack.enter_context(running([binary, "serve", "."], app))
            wait(proc, lambda: request(tcp, "/_phc/health")[0] == 200)
        pool = stack.enter_context(ThreadPoolExecutor(1))
        warm = 20
        job = pool.submit(broker, listener, path, count + warm)
        for i in range(warm + count):
            if i == warm:
                before = list(map(metrics, ports))
            reply = request(ports[1], "/index.php")
            assert reply == (200, "ok"), reply
        samples = job.result()[warm:]
        print("PNX1 stage,mean_us,median_us")
        for name, values in zip(("connect", "encode_write", "wait_read", "decode", "total"), zip(*samples)):
            print(name, statistics.mean(values)/1000, statistics.median(values)/1000)
        for tcp, initial, prefix, stages in zip(ports, before, ("phc", "phc_ndx"),
                (("body_read", "queue", "materialize", "execution"), ("connect", "identity", "call", "decode"))):
            final = metrics(tcp)
            for stage in stages:
                key = f'{prefix}_stage_seconds_count{{stage="{stage}"}}'
                assert final[key] - initial[key] == count, key
                key = key.replace("_count", "_sum")
                print(prefix, stage, "mean_us", (final[key]-initial[key])*1e6/count)
            if tcp == ports[0]:
                key = "phc_ndx_ingress_admission_nanoseconds_total"
                print("admission mean_us", (final[key]-initial[key])/1000/count)
            else:
                key = 'phc_ndx_call_duration_seconds_sum{operation="lookup",direction="outbound",class="C1"}'
                print("outbound total mean_us", (final[key]-initial[key])*1e6/count)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without -O to enable protocol checks")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--requests", type=int, default=1000)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        run(args.binary.resolve(), Path(temp), args.requests)
