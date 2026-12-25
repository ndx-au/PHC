"""Durable, payload-free validation samples."""

import datetime
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import time


OPENBSD = sys.platform.startswith("openbsd")
DARWIN = sys.platform == "darwin"
PROCESS_GROUPS = OPENBSD or DARWIN


def child_pids(pid):
    if DARWIN:
        # The RSS watchdog also spawns short-lived ps children.
        rows = subprocess.check_output(["/bin/ps", "-axww", "-o", "pid=,ppid=,args="], text=True)
        return {int(child) for child, parent, command in
                (line.split(None, 2) for line in rows.splitlines())
                if int(parent) == pid and command.endswith(" supervised-worker")}
    if OPENBSD:
        rows = subprocess.check_output(["ps", "-ax", "-o", "pid=,ppid="], text=True)
        return {int(child) for child, parent in map(str.split, rows.splitlines())
                if int(parent) == pid}
    return {int(child) for f in Path(f"/proc/{pid}/task").glob("*/children")
            for child in f.read_text().split()}


def openbsd_fds(pid):
    rows = subprocess.check_output(["fstat", "-p", str(pid)], text=True)
    # fstat marks socket descriptors with a trailing asterisk.
    files = [cols for line in rows.splitlines() if len(cols := line.split()) >= 5
             and cols[2] == str(pid) and cols[3].rstrip("*").isdigit()]
    assert files, f"no visible descriptors for {pid}"
    return files


class Supervision:
    def __init__(self):
        self.cgroup = None if PROCESS_GROUPS else delegate_memory()
        self.config = 'backend = "supervised"\n[supervision]'
        if not PROCESS_GROUPS:
            self.config += f'\ncgroup = "{self.cgroup}"'

    def pids(self, parent):
        if PROCESS_GROUPS:
            children = child_pids(parent)
            assert all(os.getpgid(pid) == pid for pid in children)
            return children
        return {int(pid) for f in self.cgroup.glob("phc-worker-*/cgroup.procs")
                for pid in f.read_text().split()}


def read(path):
    try:
        return Path(path).read_text().strip()
    except OSError:
        return None


def counters(path):
    return {key: int(value) for key, value in
            (line.split() for line in (read(path) or "").splitlines())}


def process_memory(pid):
    if PROCESS_GROUPS:
        rss = subprocess.check_output(["ps", "-p", str(pid), "-o", "rss="])
        return {"VmRSS": int(rss)}
    memory = {}
    for line in (read(f"/proc/{pid}/status") or "").splitlines():
        if line.startswith(("VmRSS:", "VmHWM:")):
            key, value, _unit = line.split()
            memory[key.rstrip(":")] = int(value)
    return memory


def group_memory(path, include_processes=False):
    def number(name):
        result = read(path / name)
        return int(result) if result and result.isdecimal() else result

    sample = {
        "current_bytes": number("memory.current"),
        "peak_bytes": number("memory.peak"),
        "limit_bytes": number("memory.max"),
        "swap_bytes": number("memory.swap.current"),
        "events": counters(path / "memory.events"),
        "cpu_usec": counters(path / "cpu.stat").get("usage_usec"),
        "memory_breakdown_bytes": {key: value
                                   for key, value in counters(path / "memory.stat").items()
                                   if key in ("anon", "file", "kernel", "sock", "slab")},
    }
    if include_processes:
        sample["process_memory_kib"] = [process_memory(pid)
                                        for pid in (read(path / "cgroup.procs") or "").split()]
    return sample


class Evidence:
    def __init__(self, path, lane, sample_interval=2):
        self.path = path
        self.lane = lane
        self.group = None
        self.database = None
        self.stage = "startup"
        self.sample_interval = sample_interval
        self.started = time.monotonic()
        self.boot = read("/proc/sys/kernel/random/boot_id")
        self.lock = threading.Lock()
        self.done = threading.Event()
        self.thread = None

    def __enter__(self):
        if self.path:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            self.file = open(self.path, "x", opener=lambda path, flags: os.open(path, flags, 0o600))
            directory = os.open(self.path.parent, os.O_DIRECTORY)
            try:
                os.fsync(directory)
            finally:
                os.close(directory)
            self.mark("startup")
            if self.sample_interval is not None:
                self.thread = threading.Thread(target=self.sample_periodically, daemon=True)
                self.thread.start()
        return self

    def sample_periodically(self):
        while not self.done.wait(self.sample_interval):
            with self.lock:
                self.write("sample")

    def mark(self, stage, **data):
        if self.path:
            with self.lock:
                self.stage = stage
                self.write("stage", **data)

    def note(self, kind, **data):
        if self.path:
            with self.lock:
                self.write(kind, **data)

    def write(self, kind, **data):
        host = dict(line.split(":", 1) for line in (read("/proc/meminfo") or "").splitlines())
        event = {
            "utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            "elapsed_seconds": round(time.monotonic() - self.started, 3),
            "boot_id": self.boot,
            "lane": self.lane,
            "kind": kind,
            "stage": self.stage,
            "host_kib": {key: int(host[key].split()[0])
                         for key in ("MemAvailable", "SwapTotal", "SwapFree") if key in host},
            "host_memory_pressure": read("/proc/pressure/memory"),
            "host_io_pressure": read("/proc/pressure/io"),
            **data,
        }
        group = self.group
        if group is not None:
            event["cgroups"] = {"service": group_memory(group)}
            event["cgroups"].update({leaf.name: group_memory(leaf, include_processes=True)
                                     for leaf in group.glob("phc-worker-*")})
        if self.database is not None:
            event.setdefault("cgroups", {})["database"] = group_memory(self.database)
        self.file.write(json.dumps(event) + "\n")
        self.file.flush()
        os.fsync(self.file.fileno())

    def __exit__(self, exc_type, _error, _traceback):
        if self.path:
            self.done.set()
            if self.thread is not None:
                self.thread.join()
            try:
                if exc_type is None and self.stage not in ("pass", "fail"):
                    self.mark("exit")
                elif exc_type is not None:
                    self.mark("fail", prior_stage=self.stage, error_type=exc_type.__name__)
            finally:
                self.file.close()


def process_cgroup(pid):
    for line in (read(f"/proc/{pid}/cgroup") or "").splitlines():
        if line.startswith("0::"):
            return Path("/sys/fs/cgroup") / line[3:].lstrip("/")
    return None


def delegate_memory():
    group = process_cgroup(os.getpid())
    if group is None or "memory" not in (read(group / "cgroup.controllers") or "").split():
        raise SystemExit("start this test via systemd-run --user --property=Delegate=memory")
    frontend = group / "frontend"
    try:
        frontend.mkdir()
        (frontend / "cgroup.procs").write_text(str(os.getpid()))
        (group / "cgroup.subtree_control").write_text("+memory")
    except OSError as error:
        raise SystemExit(f"cannot use the delegated cgroup: {error}") from error
    return group


def main():
    """Record stage and memory evidence around a bounded test command."""
    import argparse

    parser = argparse.ArgumentParser(description=main.__doc__)
    parser.add_argument("--lane", required=True)
    parser.add_argument("--log", required=True, type=Path)
    parser.add_argument("--evidence", required=True, type=Path)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not command:
        parser.error("provide a command after --")
    args.log.parent.mkdir(parents=True, exist_ok=True)
    with Evidence(args.evidence, args.lane) as journal, open(
        args.log, "x", buffering=1, opener=lambda path, flags: os.open(path, flags, 0o600)
    ) as output:
        journal.group = process_cgroup(os.getpid())
        journal.mark("running")
        with subprocess.Popen(
            command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace"
        ) as process:
            for line in process.stdout:
                output.write(line)
                if line.startswith("test result:"):
                    os.fsync(output.fileno())
                    journal.mark("suite_result", result=line.strip())
            status = process.wait()
        os.fsync(output.fileno())
        journal.mark("pass" if status == 0 else "fail", exit=status)
    return status if status >= 0 else 128 - status


if __name__ == "__main__":
    raise SystemExit(main())
