#!/usr/bin/env python3
"""Compare PHC and PHP-FPM with the same locked Symfony profile over loopback FastCGI."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import runpy
import shutil
import socket
import struct
import sys
import subprocess
import tempfile
import threading
import time
from urllib.request import urlopen

profile = runpy.run_path(str(Path(__file__).with_name("qualify-symfony.py")))
clock = time.monotonic
ROLES = ("phc", "fpm")
LIMITS = ("min_rps", "max_p95_ms", "max_p99_ms", "max_rss_mib_per_min", "max_recovery_ms")
PAYLOAD = b"value=blue"
PROFILE = profile["PROFILE"]


def require(valid, reason):
    if not valid:
        raise ValueError(reason)


def digest(path):
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def fingerprint(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, allow_nan=False).encode()).hexdigest()


def boundary(plan):
    return (0.25, 1) if plan["smoke"] else (300, 1800)


def freeze(args, binaries):
    limits = json.loads(args.limits.read_text())
    require(set(limits) == set(LIMITS), f"require limits {LIMITS}")
    for name, value in limits.items():
        require(type(value) in (int, float) and math.isfinite(value) and value > 0, name)
    versions = {role: subprocess.check_output([path, "-v"], text=True).splitlines()[0]
                for role, path in binaries.items()}
    require(versions["fpm"].startswith("PHP 8.4.") and "fpm-fcgi" in versions["fpm"],
            "PHP 8.4 FPM required")
    return dict(smoke=args.smoke, hardware=args.hardware, machine=platform.machine(),
                kernel=platform.release(), versions=versions, limits=limits,
                artifacts={r: digest(b) for r, b in binaries.items()},
                inputs={name: digest(PROFILE / name) for name in
                        ("composer.lock", "composer.json", "public/index.php")},
                config=dict(workers=1, clients=1, supervised=bool(args.supervised_cgroup), transport="FastCGI", opcache=False,
                            action="POST /items/42", payload=PAYLOAD.decode(),
                            harness=digest(Path(__file__))))


def request(port, root, key=42):
    def record(kind, body=b""):
        return struct.pack("!BBHHBB", 1, kind, 1, len(body), 0, 0) + body

    def field(size):
        return bytes([size]) if size < 128 else struct.pack("!I", size | 0x80000000)

    env = {"REQUEST_METHOD": "POST", "REQUEST_URI": f"/items/{key}",
           "SCRIPT_NAME": "/index.php", "SCRIPT_FILENAME": str(root / "public/index.php"),
           "SERVER_PROTOCOL": "HTTP/1.1", "SERVER_NAME": "localhost", "SERVER_PORT": "80",
           "HTTP_HOST": "localhost", "REMOTE_ADDR": "127.0.0.1", "REDIRECT_STATUS": "200",
           "CONTENT_LENGTH": str(len(PAYLOAD)), "CONTENT_TYPE": "application/x-www-form-urlencoded"}
    params = b"".join(field(len(k)) + field(len(v)) + k + v for k, v in
                      ((k.encode(), v.encode()) for k, v in env.items()))
    packet = (record(1, struct.pack("!HB5x", 1, 0)) + record(4, params) +
              record(4) + record(5, PAYLOAD) + record(5))
    start = clock()
    with socket.create_connection(("127.0.0.1", port), timeout=10) as sock, sock.makefile("rb") as stream:
        sock.sendall(packet)
        response = bytearray()
        while True:
            version, kind, ident, size, pad, _ = struct.unpack("!BBHHBB", stream.read(8))
            body = stream.read(size)
            require(version == ident == 1 and len(body) == size and len(stream.read(pad)) == pad,
                    "bad FastCGI record")
            if kind == 3:
                require(body == bytes(8), "failed FastCGI request")
                break
            if kind == 6:
                response.extend(body)
    elapsed = (clock() - start) * 1000
    headers, body = response.split(b"\r\n\r\n", 1)
    require(b"Status: 201 " in headers and json.loads(body) == {"id": key, "value": "blue"},
            "incorrect Symfony response")
    return elapsed


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@contextmanager
def service(role, binary, root, cgroup):
    port = free_port()
    http = free_port()
    while http == port:
        http = free_port()
    if role == "phc":
        supervision = f"backend = 'supervised'\n[supervision]\ncgroup = {json.dumps(str(cgroup))}" if cgroup else ""
        (root / "phc.toml").write_text(f'''[http]
document_root="public"
listen="127.0.0.1:{http}"
fastcgi_listen="127.0.0.1:{port}"
front_controller="index.php"
[runtime]
workers=1
{supervision}
[php.session]
save_path="sessions"
[sandbox]
allow_file_databases=true
''')
        command = [binary, "serve", "."]
    else:
        (root / "pool.conf").write_text(f'''[global]
error_log = {root}/fpm.log
[app]
listen = 127.0.0.1:{port}
pm = static
pm.max_children = 1
''')
        command = [binary, "-F", "-y", "pool.conf", "-n", "-d", "extension=pdo",
                   "-d", "extension=pdo_sqlite", "-d", "extension=mbstring"]
    with subprocess.Popen(command, cwd=root) as proc:
        try:
            deadline = clock() + 10
            while proc.poll() is None and clock() < deadline:
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=.5):
                        break
                except OSError:
                    time.sleep(.01)
            else:
                raise ValueError(f"{role} startup failed")
            yield proc, port, http
        finally:
            if proc.poll() is None:
                proc.terminate()
            try:
                require(proc.wait(timeout=10) == 0, f"{role} shutdown failed")
            except subprocess.TimeoutExpired:
                proc.kill()
                raise


def metrics(port):
    with urlopen(f"http://127.0.0.1:{port}/_phc/metrics", timeout=4) as reply:
        return {line.split()[0]: float(line.split()[1]) for line in reply.read().decode().splitlines()
                if line and not line.startswith("#")}


def rss(pid):
    # Account for the FPM master and its fixed worker, or the threaded PHC process.
    base = Path(f"/proc/{pid}")
    pages = int((base / "statm").read_text().split()[1])
    return (pages * os.sysconf("SC_PAGE_SIZE") / 2**20 +
            sum(rss(child) for child in (base / "task" / str(pid) / "children").read_text().split()))


def stages(before, after, requests, busy):
    report = {"peak_sampled_busy": max(busy)}
    for stage in ("queue", "execution"):
        key = 'phc_stage_seconds_count{stage="' + stage + '"}'
        require(after[key] - before[key] == requests, f"incorrect {stage} boundary")
        total = key.replace("_count", "_sum")
        report[f"mean_{stage}_ms"] = (after[total] - before[total]) * 1000 / requests
    def replacements(snapshot):
        return sum(v for k, v in snapshot.items() if k.startswith("phc_supervised_worker_replacements_total"))
    # Threads have no replacement supervisor. Do not invent a zero measurement.
    report["worker_replacements"] = (replacements(after) - replacements(before)
                                     if any(k.startswith("phc_supervised_worker_replacements_total")
                                            for k in before) else None)
    return report


def measure(role, binary, plan, root, repetition, cgroup):
    warmup, duration = boundary(plan)
    require(digest(binary) == plan["artifacts"][role], "changed binary")
    with service(role, binary, root, cgroup) as (proc, port, http):
        start = clock()
        while clock() - start < warmup:
            request(port, root)
        warm = clock() - start
        before = metrics(http) if role == "phc" else {}
        busy = []
        done = threading.Event()

        def sample():
            while not done.wait(.1 if plan["smoke"] else 1):
                busy.append(metrics(http)["phc_php_threads_busy"])

        with ThreadPoolExecutor(max_workers=1) as executor:
            monitor = executor.submit(sample) if role == "phc" else None
            try:
                start_rss = rss(proc.pid)
                latencies = []
                start = clock()
                while clock() - start < duration:
                    latencies.append(request(port, root))
                elapsed = clock() - start
                growth = (rss(proc.pid) - start_rss) * 60 / elapsed
            finally:
                done.set()
            if monitor:
                monitor.result()
        count = len(latencies)
        latencies.sort()
        timing = stages(before, metrics(http), count, busy) if role == "phc" else None
    profile["check_rows"](root, [(42, "blue")])
    start = clock()
    with service(role, binary, root, cgroup) as (_, port, _):
        request(port, root, 43)
        recovery = (clock() - start) * 1000
        profile["check_rows"](root, [(42, "blue"), (43, "blue")])
    return dict(role=role, repetition=repetition, plan=fingerprint(plan), digest=digest(binary),
                warmup_secs=warm, measured_secs=elapsed, requests=count, stages=timing,
                p95_ms=latencies[math.ceil(count * .95)-1], p99_ms=latencies[math.ceil(count * .99)-1],
                rss_mib_per_min=growth, recovery_ms=recovery)


def validate(plan, rows):
    warm, duration = boundary(plan)
    expected = {(role, i) for role in ROLES for i in (1, 2, 3)}
    require(len(rows) == len(expected) and {(r["role"], r["repetition"]) for r in rows} == expected,
            "missing or duplicate repetition")
    for r in rows:
        require(r["plan"] == fingerprint(plan) and r["digest"] == plan["artifacts"][r["role"]],
                "plan or binary digest mismatch")
        require(warm <= r["warmup_secs"] < warm + 15 and duration <= r["measured_secs"] < duration + 15,
                "incomplete measurement window")
        require(type(r["requests"]) is int and r["requests"] > 0, "empty workload")
        require(0 < r["p95_ms"] <= r["p99_ms"] and r["recovery_ms"] > 0, "invalid timing")
        if r["role"] == "phc":
            counts = r["stages"]
            if plan["config"]["supervised"]:
                require(0 <= counts["worker_replacements"] < math.inf, "replacement counts required")
            for key in ("mean_queue_ms", "mean_execution_ms", "peak_sampled_busy"):
                require(0 <= counts[key] < math.inf, "invalid stage metric")
        r["rps"] = r["requests"] / r["measured_secs"]
        for key in LIMITS:
            value = r[key[4:]]
            bound = plan["limits"][key]
            require(math.isfinite(value) and (value >= bound if key.startswith("min") else value <= bound),
                    f"{r['role']} repetition {r['repetition']} failed {key}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--phc", type=Path, required=True)
    parser.add_argument("--fpm", type=Path, required=True)
    parser.add_argument("--limits", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--hardware", required=True, help="public-safe machine profile")
    parser.add_argument("--supervised-cgroup", type=Path, help="delegated PHC worker cgroup")
    parser.add_argument("--smoke", action="store_true", help="exercise tooling only")
    args = parser.parse_args()
    binaries = {name: getattr(args, name).resolve() for name in ROLES}
    plan = freeze(args, binaries)
    args.output.mkdir()
    (args.output / "plan.json").write_text(json.dumps(plan, indent=2, allow_nan=False))
    print("Locked plan", fingerprint(plan), flush=True)
    rows = []
    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory)
        profile["install"](work)
        for name, sha in plan["inputs"].items():
            require(digest(work / name) == sha, f"changed fixture {name}")
        for repetition in (1, 2, 3):
            for role in ROLES:
                root = work / f"{role}-{repetition}"
                root.mkdir()
                for name in ("vendor", "public"):
                    shutil.copytree(work / name, root / name)
                result = measure(role, binaries[role], plan, root, repetition, args.supervised_cgroup)
                rows.append(result)
                (args.output / f"{root.name}.json").write_text(json.dumps(result, indent=2, allow_nan=False))
                print("Measured", role, repetition, flush=True)
    validate(plan, rows)
    report = dict(plan=plan, runs=rows, scope="tooling only" if args.smoke else "candidate measurements")
    (args.output / "comparison.json").write_text(json.dumps(report, indent=2, allow_nan=False))
    print("PASS", report["scope"])


def verify():
    parser = argparse.ArgumentParser(description="Check six measured files against a retained plan digest")
    parser.add_argument("directory", type=Path)
    parser.add_argument("digest")
    parser.add_argument("--allow-smoke", action="store_true")
    args = parser.parse_args(sys.argv[2:])
    plan = json.loads((args.directory / "plan.json").read_text())
    require(fingerprint(plan) == args.digest, "changed plan")
    require(args.allow_smoke or not plan["smoke"], "short run cannot qualify")
    rows = [json.loads((args.directory / f"{role}-{index}.json").read_text())
            for role in ROLES for index in (1, 2, 3)]
    validate(plan, rows)
    print("PASS", "tooling only" if plan["smoke"] else "candidate measurements")


if __name__ == "__main__":
    if sys.argv[1:2] == ["verify"]:
        verify()
    else:
        main()
