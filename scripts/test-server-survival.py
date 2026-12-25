#!/usr/bin/env python3
"""HTTP request timeout/cancel stress against a disposable PHC server.

Starts `phc serve` on a loopback port, issues a slow request that should hit the
request timeout, then confirms a follow-up request still succeeds and upload
temps under the document-root parent are cleaned. This is survival evidence for
cooperative timeout/cancellation — not a hard OS quota proof.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import signal
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path


def free_port() -> int:
    with socket.socket() as s:
        s.bind(('127.0.0.1', 0))
        return s.getsockname()[1]


def http_get(url: str, timeout: float) -> tuple[int, bytes]:
    try:
        with urllib.request.urlopen(url, timeout=timeout) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--output', type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    port = free_port()
    results: list[dict] = []
    with tempfile.TemporaryDirectory(prefix='phc-survive-') as temp:
        root = Path(temp)
        doc = root / 'public'
        doc.mkdir()
        (doc / 'ok.php').write_text('<?php echo "ok";')
        (doc / 'slow.php').write_text(
            '<?php $t=microtime(true); while(microtime(true)-$t<30){ usleep(50000); } echo "late";'
        )
        (doc / 'upload.php').write_text(
            '<?php echo isset($_FILES["f"]["tmp_name"]) ? "got" : "none";'
        )
        cfg = root / 'phc.toml'
        cfg.write_text(
            '\n'.join(
                [
                    '[http]',
                    f'listen = "127.0.0.1:{port}"',
                    'document_root = "public"',
                    'max_body_mb = 4',
                    'max_upload_mb = 2',
                    'upload_tmp_dir = "uploads"',
                    '',
                    '[runtime]', 'workers = 2', '[limits]', 'request_timeout_secs = 2',
                    '[sandbox]',
                    'allowed_roots = ["public"]',
                    'allow_network = false',
                    'allow_file_databases = false',
                    '',
                ]
            )
        )
        (root / 'uploads').mkdir()
        env = {'PATH': os.defpath, 'LANG': 'C.UTF-8'}
        # Discard logs to a file so a full stderr pipe cannot stall the server.
        log_path = root / 'server.log'
        log_file = log_path.open('wb')
        proc = subprocess.Popen(
            [str(binary), 'serve', str(cfg)],
            cwd=root,
            stdout=log_file,
            stderr=subprocess.STDOUT,
            env=env,
            start_new_session=True,
        )
        try:
            base = f'http://127.0.0.1:{port}'
            ready = False
            for _ in range(50):
                try:
                    status, body = http_get(f'{base}/ok.php', 1.0)
                    if status == 200 and body == b'ok':
                        ready = True
                        break
                except Exception:
                    time.sleep(0.1)
            results.append({'case': 'startup', 'ok': ready})
            if not ready:
                raise SystemExit('server did not become ready')

            start = time.monotonic()
            timed_out = False
            status = None
            try:
                status, body = http_get(f'{base}/slow.php', 8.0)
            except Exception:
                timed_out = True
                body = b''
            elapsed = round(time.monotonic() - start, 3)
            # The VM may signal its limit just before the dispatch timer.
            slow_ok = status in (500, 504) and body != b'late'
            results.append(
                {
                    'case': 'slow-request-bounded',
                    'elapsed_seconds': elapsed,
                    'client_timeout': timed_out,
                    'status': status,
                    'ok': slow_ok and elapsed < 15,
                }
            )

            status, body = http_get(f'{base}/ok.php', 5.0)
            results.append(
                {
                    'case': 'post-timeout-ok',
                    'status': status,
                    'body': body.decode('utf-8', 'replace'),
                    'ok': status == 200 and body == b'ok',
                }
            )

            boundary = 'SURVIVE'
            payload = (
                f'--{boundary}\r\n'
                'Content-Disposition: form-data; name="f"; filename="a.txt"\r\n'
                'Content-Type: text/plain\r\n\r\n'
                'hello\r\n'
                f'--{boundary}--\r\n'
            ).encode()
            req = urllib.request.Request(
                f'{base}/upload.php',
                data=payload,
                method='POST',
                headers={
                    'Content-Type': f'multipart/form-data; boundary={boundary}',
                    'Content-Length': str(len(payload)),
                },
            )
            with urllib.request.urlopen(req, timeout=5) as resp:
                up_status, up_body = resp.status, resp.read()
            # Allow a short settle for UploadGuard drop.
            time.sleep(0.2)
            leftovers = [
                p
                for p in root.rglob('*')
                if p.is_file() and 'php' not in p.suffix and p.name != 'phc.toml' and p != log_path
            ]
            results.append(
                {
                    'case': 'multipart-cleanup',
                    'status': up_status,
                    'body': up_body.decode('utf-8', 'replace'),
                    'leftover_files': [str(p.relative_to(root)) for p in leftovers],
                    'ok': up_status == 200 and up_body == b'got' and not leftovers,
                }
            )
        finally:
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid, signal.SIGKILL)
                proc.wait(timeout=5)
            log_file.close()

    report = {
        'schema': 1,
        'binary_sha256': hashlib.sha256(binary.read_bytes()).hexdigest(),
        'platform': platform.system(),
        'listen': f'127.0.0.1:{port}',
        'results': results,
        'passed': all(r.get('ok') for r in results),
    }
    text = json.dumps(report, indent=2)
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(text + '\n')
    print(text)
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
