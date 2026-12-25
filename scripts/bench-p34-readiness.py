#!/usr/bin/env python3
"""Linux FastCGI qualification. Requires Docker, taskset, rustc and 8 available CPUs."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, ExitStack
from http.client import HTTPConnection
import json
import math
import os
from pathlib import Path
import runpy
import socket
import sqlite3
import statistics
import struct
import subprocess
import tempfile
from time import monotonic, sleep

SCRIPTS = Path(__file__).resolve().parent
LOOPBACK = "127.0.0.1"
IMAGE = "php:8.4-fpm-alpine"
AUTOLOAD = "b1_autoload"
COMPOSITE = "c2_composite"
CPUS = sorted(os.sched_getaffinity(0))


def fixtures(root):
    public = root / "public"
    p27 = runpy.run_path(str(SCRIPTS / "bench-p27-sso.py"))
    p27["fixtures"](public)
    cases = runpy.run_path(str(SCRIPTS / "bench-p30-vm.py"))["cases"](SCRIPTS, p27)
    db = sqlite3.connect(public / "data.sqlite")
    db.execute("CREATE TABLE fortunes (id INTEGER PRIMARY KEY, message TEXT)")
    db.executemany("INSERT INTO fortunes VALUES (?, ?)",
                   [(i, f"<fortune> {i} & 'friends'") for i in range(15)])
    db.commit()
    db.close()
    row = '<item id="1">sample</item>'
    xml = "<root>" + row * ((262144-13)//len(row))
    (public / "data.xml").write_text(xml.ljust(262144-7) + "</root>")
    cases.update({
        "c1_plaintext": "echo 'Hello, World!';",
        "c1_fortunes": """
$db = new PDO('sqlite:'.__DIR__.'/data.sqlite');
foreach ($db->query('SELECT message FROM fortunes ORDER BY message')->fetchAll() as $row)
    echo '<p>', htmlspecialchars($row['message'], ENT_QUOTES, 'UTF-8'), '</p>';
""",
        COMPOSITE: """
$config = [];
for ($i=0; $i<400; $i++) $config['key'.$i] = 'value'.$i;
$db = new PDO('sqlite:'.__DIR__.'/data.sqlite');
$rows = [];
for ($i=0; $i<15; $i++)
    $rows[] = $db->query('SELECT message FROM fortunes WHERE id='.$i)->fetchColumn();
echo json_encode([$config, $rows]);
""",
        "exact256": """
$doc = new DOMDocument();
$doc->loadXML(file_get_contents(__DIR__.'/data.xml'));
$xp = new DOMXPath($doc);
for ($i=0; $i<2; $i++) echo $xp->query('//item[@id="1"]')->length, '/';
""",
        "d1_session": """
if (!session_start()) exit('failed');
$_SESSION['held'] = 1;
usleep(120000);
session_write_close();
echo 'released';
""",
    })
    for name, body in cases.items():
        (public / f"{name}.php").write_text("<?php\n" + body)
    for directory in ("sessions", "fpm-sessions", "scratch"):
        (root / directory).mkdir()
    (public / "version.php").write_text("<?php echo PHP_VERSION, '/', (int)opcache_get_status(false)['opcache_enabled'];")
    return cases.keys()


def packet(name, client):
    def record(kind, body=b""):
        return struct.pack("!BBHHBB", 1, kind, 1, len(body), 0, 0) + body

    path = f"/{name}.php"
    env = dict(REQUEST_METHOD="GET", REQUEST_URI=path, SCRIPT_NAME=path,
               SCRIPT_FILENAME="/bench/public" + path, SERVER_PROTOCOL="HTTP/1.1",
               HTTP_HOST="localhost", REMOTE_ADDR=LOOPBACK, REDIRECT_STATUS="200",
               HTTP_COOKIE=f"PHPSESSID=qualification000000000000{client}")
    params = b"".join(bytes([len(k), len(v)]) + k.encode() + v.encode() for k, v in env.items())
    return record(1, struct.pack("!HB5x", 1, 0)) + record(4, params) + record(4) + record(5)


def fetch(port, data):
    start = monotonic()
    with socket.create_connection((LOOPBACK, port), timeout=15) as sock, sock.makefile("rb") as stream:
        sock.sendall(data)
        result = bytearray()
        while True:
            version, kind, ident, size, pad, _ = struct.unpack("!BBHHBB", stream.read(8))
            chunk = stream.read(size)
            assert version == ident == 1 and len(chunk) == size and len(stream.read(pad)) == pad
            if kind == 3:
                assert len(chunk) == 8 and chunk[:5] == bytes(5), (chunk, result[:500])
                break
            assert kind == 6, chunk
            result.extend(chunk)
    elapsed = (monotonic()-start)*1000
    headers, body = bytes(result).split(b"\r\n\r\n", 1)
    assert b"Status:" not in headers or b"Status: 200" in headers, (headers, body[:100])
    assert body and body != b"failed", body
    return elapsed, body


def free_port():
    with socket.socket() as sock:
        sock.bind((LOOPBACK, 0))
        return sock.getsockname()[1]


@contextmanager
def service(root, binary, workers=4, mode="checked", ttl=0, width=2):
    port, http = free_port(), free_port()
    while http == port:
        http = free_port()
    affinity = ",".join(map(str, CPUS[:width]))
    if binary:
        files = [f"public/Example/Item{i}.php" for i in range(200)] if mode == "immutable" else []
        (root / "phc.toml").write_text(f"""[http]
listen="{LOOPBACK}:{http}"
fastcgi_listen="{LOOPBACK}:{port}"
document_root="public"
upload_tmp_dir="scratch"
request_log=false
[runtime]
workers={workers}
[code]
validation="{mode}"
revalidate_ms={ttl}
preload={json.dumps(files)}
[php.session]
save_path="sessions"
[sandbox]
allow_file_databases=true
""")
        command = [binary, "serve", "."]
    else:
        (root / "pool.conf").write_text(f"""[global]
error_log=/bench/fpm.log
[app]
listen={LOOPBACK}:{port}
pm=static
pm.max_children={workers}
php_value[session.save_path]=/bench/fpm-sessions
""")
        command = ["docker", "run", "--rm", "-u", f"{os.getuid()}:{os.getgid()}",
                   "--network=host", "--cpuset-cpus", affinity, "-v", f"{root}:/bench",
                   IMAGE, "php-fpm", "-F", "-y", "/bench/pool.conf",
                   "-d", "opcache.enable=1", "-d", "opcache.file_update_protection=0"]
    with subprocess.Popen(["taskset", "-c", affinity, *command], cwd=root,
                          env=dict(os.environ, TMPDIR=str(root / "scratch"))) as proc:
        try:
            for _ in range(500):
                assert proc.poll() is None, "startup failed"
                try:
                    with socket.create_connection((LOOPBACK, port), timeout=1):
                        break
                except ConnectionRefusedError:
                    sleep(.02)
            else:
                raise TimeoutError("startup")
            yield port, http, proc.pid
        finally:
            if proc.poll() is None:
                proc.terminate()
            proc.wait(timeout=15)


def batch(port, name, expected, clients, count):
    def load(i):
        data = packet(name, i)
        times = []
        for _ in range(count):
            elapsed, body = fetch(port, data)
            assert body == expected, (name, body[:100], expected[:100])
            times.append(elapsed)
        return times

    with ThreadPoolExecutor(clients) as pool:
        start = monotonic()
        times = sum(pool.map(load, range(clients)), [])
        return statistics.median(times), len(times)/(monotonic()-start)


def matched(root, binary, names):
    expected = {}
    for engine, mode, ttl, workloads in [(None, "FPM", 0, names), (binary, "checked", 0, names),
                                         (binary, "checked", 2000, [AUTOLOAD]),
                                         (binary, "immutable", 0, [AUTOLOAD])]:
        with service(root, engine, mode=mode, ttl=ttl) as (port, _, _):
            if not engine:
                version = fetch(port, packet("version", 0))[1]
                assert version.startswith(b"8.4.") and version.endswith(b"/1"), version
                print("FPM version/OPcache", version)
            for name in workloads:
                if not engine:
                    expected[name] = fetch(port, packet(name, 0))[1]
                batch(port, name, expected[name], 4, 2)
                median, _ = batch(port, name, expected[name], 4, 8)
                print(mode, ttl, name, round(median, 3), "ms", flush=True)
    return expected


def scaling(root, binary, expected):
    counters = runpy.run_path(str(SCRIPTS / "bench-p32-preload.py"))["counters"]
    assert len(CPUS) >= 8
    control = root / "control"
    subprocess.run(["rustc", "-O", "--edition", "2024", SCRIPTS / "bench-cpu-control.rs",
                    "-o", control], check=True)
    results = {2: [], 4: [], 8: []}
    for order in [(2, 4, 8), (4, 8, 2), (8, 2, 4)]:
        subprocess.run(["taskset", "-c", ",".join(map(str, CPUS[:8])), control, *map(str, order)],
                       check=True)
        for workers in order:
            with service(root, binary, workers, "immutable", width=8) as (port, http, _):
                batch(port, AUTOLOAD, expected, workers, 5)
                conn = HTTPConnection(LOOPBACK, http, timeout=5)
                try:
                    initial = counters(conn)
                    _, rps = batch(port, AUTOLOAD, expected, workers, 100)
                    assert counters(conn)[2:] == initial[2:], "warm recompilation"
                finally:
                    conn.close()
                results[workers].append(rps)
                print("workers", workers, "RPS", round(rps, 2), flush=True)
    medians = {w: statistics.median(values) for w, values in results.items()}
    print("median RPS", medians)
    return medians[8] > medians[4] > medians[2]


def resources(root, pid):
    proc = Path(f"/proc/{pid}")
    rss = int((proc / "statm").read_text().split()[1])*os.sysconf("SC_PAGE_SIZE")/2**20
    return dict(rss_mib=rss, fds=len(list((proc / "fd").iterdir())),
                scratch=sum(not p.is_dir() for p in (root / "scratch").rglob("*")))


def chaos(port, http, data, expected):
    with ExitStack() as stack:
        clients = []
        for _ in range(32):
            slow = stack.enter_context(socket.create_connection((LOOPBACK, http), timeout=5))
            clients.append(slow)
            slow.sendall(b"GET /c2_composite.php HTTP/1.1\r\nHost: localhost\r\nX-Slow: ")
        for i in range(512):
            with socket.create_connection((LOOPBACK, port), timeout=5) as client:
                client.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
                client.sendall(data)
            if i % 16 == 0:
                for slow in clients:
                    slow.sendall(b"x")
                sleep(.1)
                assert fetch(port, data)[1] == expected


def reliability(root, binary, expected):
    with service(root, binary) as (port, http, pid):
        data = packet(COMPOSITE, 0)
        batch(port, COMPOSITE, expected, 4, 100)
        sleep(.5)
        before = resources(root, pid)
        print("start", before, flush=True)

        def loop(_):
            samples = []
            while (offset := monotonic()-start) < 60:
                elapsed, body = fetch(port, data)
                assert body == expected
                samples.append((int(offset//10), elapsed))
            return samples

        with ThreadPoolExecutor(4) as pool:
            start = monotonic()
            samples = sum(pool.map(loop, range(4)), [])
        sleep(.5)
        after = resources(root, pid)
        windows = []
        for i in range(6):
            times = sorted(ms for window, ms in samples if window == i)
            windows.append(times[math.ceil(.99*len(times))-1])
        print("60s requests", len(samples), "errors 0", "end", after, "p99 ms", windows,
              "variance ms²", statistics.pvariance(windows), flush=True)
        chaos(port, http, data, expected)
        sleep(1)
        batch(port, COMPOSITE, expected, 4, 25)
        sleep(.5)
        final = resources(root, pid)
        print("after chaos and recovery", final)
        assert before["fds"] == after["fds"] == final["fds"]
        assert before["scratch"] == after["scratch"] == final["scratch"] == 0


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without -O to enable parity checks")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        directory = Path(temp)
        cases = fixtures(directory)
        sleep(2.1)
        phc = args.binary.resolve()
        outputs = matched(directory, phc, cases)
        scaled = scaling(directory, phc, outputs[AUTOLOAD])
        reliability(directory, phc, outputs[COMPOSITE])
        if not scaled:
            raise SystemExit("autoload scaling gate failed")
