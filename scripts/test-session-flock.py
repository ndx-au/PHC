#!/usr/bin/env python3
"""Exercise file sessions through two supervised PHP processes on Linux."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import fcntl
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.request

from validation_evidence import Supervision


def wait_for(condition, delay=0.005):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        if value := condition():
            return value
        time.sleep(delay)
    raise AssertionError(f"timed out waiting for {condition}")


def fixtures(public):
    public.mkdir()
    for name, action in {
        "init": "$_SESSION['n'] = 0;",
        "read": "",
        "increment": """
            $n = $_SESSION['n'];
            usleep(10000);
            $_SESSION['n'] = $n + 1;
        """,
        "write": """
            file_put_contents(__DIR__.'/writer', getmypid());
            $_SESSION['payload'] = str_repeat('x', 8 * 1024 * 1024);
            $_SESSION['n'] = 999;
        """,
        "racing": """
            file_put_contents(__DIR__.'/writing', getmypid());
            while (!file_exists(__DIR__.'/rotating')) { usleep(1000); }
            usleep(20000);
            $_SESSION['n'] = $_SESSION['n'] + 1;
        """,
        "rotate": """
            if (!session_regenerate_id(true)) { exit('rotation failed'); }
        """,
        "hold": """
            file_put_contents(__DIR__.'/locked', getmypid());
            while (!file_exists(__DIR__.'/release')) { usleep(5000); }
            $_SESSION['n'] = $_SESSION['n'] + 1;
        """,
        "gc": "$_SESSION['n'] = session_gc();",
    }.items():
        start = "file_put_contents(__DIR__.'/rotating', getmypid());" if name == "rotate" else ""
        (public / f"{name}.php").write_text("<?php\n" + start + """
if (!session_start(['gc_probability' => 0])) { exit('start failed'); }
""" + action + """
echo getmypid(), ':', session_id(), ':', ($_SESSION['n'] ?? 0);
""")
    # Both workers read the same snapshot before either may publish. Atomic
    # replacement alone cannot serialize this read-modify-write operation.
    (public / "unlocked.php").write_text("""<?php
$path = __DIR__.'/counter';
$n = (int)file_get_contents($path);
$side = $_GET['side'] == 'a' ? 'a' : 'b';
$peer = $side == 'a' ? 'b' : 'a';
file_put_contents(__DIR__.'/ready'.$side, '1');
while (!file_exists(__DIR__.'/ready'.$peer)) { usleep(1000); }
$tmp = $path.getmypid();
file_put_contents($tmp, (string)($n + 1));
rename($tmp, $path);
echo getmypid();
""")


def exercise(root, group, server, base, pool):
    public = root / "public"
    sessions = root / "sessions"

    def request(name, sid=None):
        headers = {"Cookie": f"PHPSESSID={sid}"} if sid else {}
        req = urllib.request.Request(base + name, headers=headers)
        with urllib.request.urlopen(req, timeout=20) as response:
            return response.read().decode()

    def call(name, sid=None):
        pid, current, n = request(name + ".php", sid).split(":")
        return int(pid), current, int(n)

    def ready():
        assert server.poll() is None
        try:
            return request("_phc/health")
        except urllib.error.URLError:
            return False

    wait_for(ready)
    _, sid, _ = call("init")
    original = sessions / f"sess_{sid}"
    results = list(pool.map(lambda _: call("increment", sid), range(40)))
    pids = {pid for pid, _, _ in results}
    assert len(pids) == 2 and pids == group.pids(server.pid)
    assert all(current == sid for _, current, _ in results)
    assert sorted(n for _, _, n in results) == list(range(1, 41))
    assert call("read", sid)[1:] == (sid, 40)
    print("PASS locked counter 40/40 across two workers")

    before = original.read_bytes()
    pending = pool.submit(call, "write", sid)
    marker = public / "writer"
    writer = int(wait_for(lambda: marker.exists() and marker.read_text()))
    assert writer in pids
    with (sessions / f".phc-lock-{sid}").open("rb") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            pass
        else:
            raise AssertionError("writer did not hold the session lock")
    # Require proof that atomic_write actually started and never renamed.
    scratch = wait_for(lambda: next(sessions.glob(f".sess_{sid}.tmp*"), None), 0.0001)
    os.kill(writer, signal.SIGKILL)
    try:
        pending.result()
    except urllib.error.HTTPError as error:
        assert error.code == 500
    else:
        raise AssertionError("killed request unexpectedly succeeded")
    assert scratch.exists() and original.read_bytes() == before
    pid, current, n = call("read", sid)
    assert pid != writer and (current, n) == (sid, 40)
    print("PASS SIGKILL during atomic write, previous bytes intact, counter 40")

    hold = pool.submit(call, "hold", sid)
    marker = public / "locked"
    holder = int(wait_for(lambda: marker.exists() and marker.read_text()))
    _, stale, _ = call("init")
    victim = sessions / f"sess_{stale}"
    os.utime(original, (1, 1))
    os.utime(victim, (1, 1))
    try:
        collector, _, removed = call("gc")
        assert collector != holder and removed >= 1
        assert original.exists() and not victim.exists() and not hold.done()
    finally:
        (public / "release").touch()
    assert hold.result()[1:] == (sid, 41)
    print("PASS GC spared locked session and removed expired peer")

    inc = pool.submit(call, "racing", sid)
    wait_for((public / "writing").exists)
    pid, new, n = call("rotate", sid)
    other, written, value = inc.result()
    assert pid != other and written == sid and value == n == 42
    assert new != sid and not original.exists()
    assert call("read", new)[1:] == (new, 42)
    print("PASS regeneration raced a writer, replacement readable, old ID retired")

    (public / "counter").write_text("0")
    workers = set(pool.map(lambda side: request("unlocked.php?side=" + side), "ab"))
    assert len(workers) == 2 and (public / "counter").read_text() == "1"
    print("PASS unlocked negative control lost one update (1/2)")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    group = Supervision()
    with tempfile.TemporaryDirectory(prefix="phc-flock-") as temp:
        root = Path(temp)
        fixtures(root / "public")
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            address = "127.0.0.1:" + str(sock.getsockname()[1])
        config = root / "phc.toml"
        config.write_text(f"""
[http]
listen = "{address}"
document_root = "public"
[runtime]
workers = 2
{group.config}
[php.session]
save_path = "sessions"
[limits]
request_timeout_secs = 15
request_memory_mb = 256
""")
        server = subprocess.Popen([args.binary.resolve(), "serve", config])
        try:
            with ThreadPoolExecutor(max_workers=8) as pool:
                exercise(root, group, server, f"http://{address}/", pool)
        finally:
            server.terminate()
            try:
                server.wait(timeout=10)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()
        assert server.returncode == 0


if __name__ == "__main__":
    main()
