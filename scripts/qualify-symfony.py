#!/usr/bin/env python3
"""Compare one locked Symfony component application on PHP 8.4 and PHC."""

import argparse
import hashlib
import http.client
import json
from pathlib import Path
import shutil
import socket
import sqlite3
import subprocess
import tempfile
import time
from urllib.parse import urlencode


PROFILE = Path(__file__).resolve().parents[1] / "tests/frameworks/symfony-profile"
CASES = [(42, "blue"), (73, "ink + paper")]


class QualificationError(Exception):
    pass


def require(condition, message):
    if not condition:
        raise QualificationError(message)


def reject(action, reason):
    try:
        action()
    except QualificationError as error:
        if reason in str(error):
            print(f"Control rejected as expected — {error}")
            return
        raise
    raise QualificationError(f"control falsely passed — expected {reason}")


def install(work):
    for name in ("composer.json", "composer.lock", "public/index.php"):
        require((PROFILE / name).is_file(), f"missing profile input {name}")
        (work / name).parent.mkdir(exist_ok=True)
        shutil.copyfile(PROFILE / name, work / name)
    command = ["composer", "install", "--no-dev", "--prefer-dist", "--no-plugins",
               "--no-scripts", "--no-interaction", "--no-progress"]
    print(" ".join(command), flush=True)
    subprocess.run(command, cwd=work, check=True, timeout=180)
    lock = work / "composer.lock"
    pins = json.loads(lock.read_text())["packages"]
    require(bool(pins), "no packages in lock")
    installed = json.loads((work / "vendor/composer/installed.json").read_text())["packages"]
    def refs(packages):
        return sorted((p["name"], p["version"], p["source"]["reference"]) for p in packages)

    require(refs(pins) == refs(installed), "package references differ from lock")
    print("composer.lock SHA256", hashlib.sha256(lock.read_bytes()).hexdigest())
    print(json.dumps(refs(installed)))


def check_rows(root, expected):
    database = root / "items.sqlite"
    require(database.is_file(), "missing SQLite database")
    conn = sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)
    try:
        rows = conn.execute("SELECT id, value FROM items ORDER BY id").fetchall()
    finally:
        conn.close()
    require(rows == expected, f"stored values differ — expected {expected}, got {rows}")
    return rows


def exercise(root, runtime, phc):
    require((root / "vendor/autoload.php").is_file(), "missing installed checkout")
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    address = f"127.0.0.1:{port}"
    (root / "phc.toml").write_text(
        f'[http]\nlisten = "{address}"\ndocument_root = "public"\n'
        'front_controller = "index.php"\n[runtime]\nworkers = 1\n'
        '[sandbox]\nallow_file_databases = true\n'
    )
    command = ([phc, "serve", "."] if runtime == "phc" else
               ["php", "-S", address, "-t", "public", "public/index.php"])
    records = []
    with subprocess.Popen(command, cwd=root) as process:
        try:
            deadline = time.monotonic() + 15
            while True:
                require(process.poll() is None, f"{runtime} stopped during startup")
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=1):
                        break
                except OSError:
                    require(time.monotonic() < deadline, f"{runtime} startup timed out")
                    time.sleep(0.05)
            for index, (key, value) in enumerate(CASES, 1):
                client = http.client.HTTPConnection(address, timeout=20)
                try:
                    client.request("POST", f"/items/{key}", urlencode({"value": value}),
                                   {"Content-Type": "application/x-www-form-urlencoded"})
                    response = client.getresponse()
                    require(response.status == 201, f"{runtime} item {key} status {response.status}")
                    body = json.loads(response.read())
                    require(body == {"id": key, "value": value}, f"{runtime} unexpected body {body}")
                finally:
                    client.close()
                records.append([response.status, body, check_rows(root, CASES[:index])])
        finally:
            if process.poll() is None:
                process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                raise QualificationError(f"{runtime} shutdown timed out") from None
    require(len(records) == len(CASES) == 2, f"{runtime} missing operations")
    print(runtime, json.dumps({"operations": len(records), "results": records}))
    return records


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--phc", required=True, type=Path)
    parser.add_argument("--controls", action="store_true")
    args = parser.parse_args()
    binary = args.phc.resolve(strict=True)
    version = subprocess.check_output(["php", "-r", "echo PHP_VERSION;"], text=True)
    require(version.startswith("8.4."), f"PHP 8.4 required, got {version}")
    print(f"PHP {version}, PHC SHA256 {hashlib.sha256(binary.read_bytes()).hexdigest()}")
    subprocess.run(["composer", "--version", "--no-plugins"], check=True)
    with tempfile.TemporaryDirectory(prefix="phc-symfony-") as tmp:
        root = Path(tmp).resolve()
        install(root)
        results = {}
        for runtime in ("php", "phc"):
            target = root / runtime
            target.mkdir()
            for directory in ("public", "vendor"):
                shutil.copytree(root / directory, target / directory)
            results[runtime] = exercise(target, runtime, binary)
            if args.controls:
                reject(lambda: check_rows(target, [(42, "wrong"), CASES[1]]), "stored values differ")
                shutil.rmtree(target / "vendor")
                reject(lambda: exercise(target, runtime, binary), "missing installed checkout")
        require(results["php"] == results["phc"], "runtime results differ")
    print("PASS — Symfony Routing and HttpFoundation, matched route and SQLite operations")


if __name__ == "__main__":
    try:
        main()
    except (QualificationError, OSError, subprocess.SubprocessError, ValueError, sqlite3.Error) as error:
        raise SystemExit(f"Symfony qualification failed — {error}") from None
