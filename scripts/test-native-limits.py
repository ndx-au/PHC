#!/usr/bin/env python3
"""Run fixed native adapters under Linux process limits or through a supervised server.

Writes public-safe JSON to stdout. Use an exact built PHC binary. This is process
stress evidence, not a proof of allocator quotas or termination of server threads.
"""
import argparse
import hashlib
import json
import http.client
import os
from pathlib import Path
import resource
import re
import signal
import subprocess
import tempfile
import time

from validation_evidence import Evidence, delegate_memory, group_memory, process_cgroup, read

CASES = {
    'baseline': ("echo 'ok';", 'ok'),
    'yaml-events': ("try {yaml_parse('['.str_repeat('[],',100000).'0]'); echo 'bad';} catch(Throwable $e) {echo 'bounded';} echo '|',yaml_parse('a: ok')['a'];", 'bounded|ok'),
    'yaml-aliases': ('''$s="a: &a [x,x,x,x,x,x,x,x,x,x]\\nb: &b [*a,*a,*a,*a,*a,*a,*a,*a,*a,*a]\\nc: &c [*b,*b,*b,*b,*b,*b,*b,*b,*b,*b]\\nd: &d [*c,*c,*c,*c,*c,*c,*c,*c,*c,*c]\\ne: [*d,*d,*d,*d,*d,*d,*d,*d,*d,*d]"; try {yaml_parse($s);echo 'bad';}catch(Throwable $e){echo 'bounded';}''', 'bounded'),
    'yaml-nesting': ("try {yaml_parse(str_repeat('[',10000).'0'.str_repeat(']',10000));echo 'bad';}catch(Throwable $e){echo 'bounded';}", 'bounded'),
    'yaml-flow-key': ("try{yaml_parse('{'.str_repeat('k: ['.str_repeat('1,',200).'0],',50).'}');echo 'bad';}catch(Throwable $e){echo 'bounded';}", 'bounded'),
    'image-headers': ("var_dump(imagecreatefromstring(hex2bin('474946383961ffffffff000000')),imagecreatetruecolor(8192,8192));$im=imagecreatetruecolor(4,4);ob_start();imagepng($im);$s=ob_get_clean();echo getimagesizefromstring($s)[0];", 'bool(false)\nbool(false)\n4'),
    'image-jpeg-header': ("var_dump(imagecreatefromstring(hex2bin('ffd8ffe000104a46494600010100000100010000ffdb')));echo 'done';", 'bool(false)\ndone'),
    'image-png-roundtrip': ("$im=imagecreatetruecolor(4,4);ob_start();imagepng($im);$s=ob_get_clean();$a=imagecreatefromstring($s);echo imagesx($a),'x',imagesy($a),'|',image_type_to_extension(IMAGETYPE_PNG,false);", '4x4|png'),
    'image-webp-roundtrip': ("$im=imagecreatetruecolor(8,8);ob_start();imagewebp($im);$s=ob_get_clean();$a=imagecreatefromstring($s);echo (int)($a!==false),'|',imagesx($a),'|',imagesy($a);", '1|8|8'),
    'image-gif-roundtrip': ("$im=imagecreatetruecolor(8,4);ob_start();imagegif($im);$s=ob_get_clean();$a=imagecreatefromstring($s);echo imagesx($a),'x',imagesy($a),'|',getimagesizefromstring($s)['mime'];", '8x4|image/gif'),
    'image-jpeg-roundtrip': ("$im=imagecreatetruecolor(8,4);ob_start();imagejpeg($im);$s=ob_get_clean();$a=imagecreatefromstring($s);echo imagesx($a),'x',imagesy($a),'|',getimagesizefromstring($s)['mime'];", '8x4|image/jpeg'),
    'decompression': ("$s=gzencode(str_repeat('x',2*1024*1024));var_dump(gzdecode($s,1024));echo gzdecode(gzencode('ok'));", 'bool(false)\nok'),
    'decompression-cap': ("$s=gzencode(str_repeat('y',4*1024*1024));var_dump(gzdecode($s,2048));echo '|',strlen(gzdecode(gzencode('z')));", 'bool(false)\n|1'),
    'xml-copies': ("$d=new DOMDocument();$a=$d->createElement('a');for($i=0;$i<200;$i++){$p=$d->createElement('p');if($p->appendChild($a)===false){echo 'bounded';break;}$a=$p;}", 'bounded'),
    'xml-deep-copy': ("$d=new DOMDocument();$r=$d->createElement('r');$d->appendChild($r);for($i=0;$i<500;$i++){$c=$d->createElement('c');$c->appendChild($d->createTextNode(str_repeat('x',20)));$r->appendChild($c);} $x=$r->cloneNode(true); echo $x->childNodes->length;", '500'),
    'session-sparse': ("$h=new SessionHandler();var_dump($h->read('01234567890123456789012345678901'));", 'bool(false)\n'),
}


def child_limits():
    resource.setrlimit(resource.RLIMIT_AS, (512 * 1024 * 1024,) * 2)
    resource.setrlimit(resource.RLIMIT_CPU, (15, 15))
    resource.setrlimit(resource.RLIMIT_FSIZE, (20 * 1024 * 1024,) * 2)
    resource.setrlimit(resource.RLIMIT_NOFILE, (128, 128))
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--evidence', type=Path, help='Sync stage and memory evidence to a new JSONL file')
    parser.add_argument('--supervised', action='store_true', help='Run the corpus through supervised HTTP in a delegated unit')
    parser.add_argument('--rounds', type=int, default=1, help='Repeated corpus passes on the same supervised worker')
    args = parser.parse_args()
    if not 1 <= args.rounds <= 32 or (args.rounds != 1 and not args.supervised):
        parser.error('--rounds accepts 1..32 and requires --supervised for repetition')
    binary = args.binary.resolve(strict=True)
    if args.supervised:
        with Evidence(args.evidence, 'native-supervised-http') as evidence:
            evidence.group = delegate_memory()
            return run_http_cases(binary, evidence, args.rounds)
    if not hasattr(os, 'wait4'):
        parser.error('Linux wait4 is required for individual peak RSS measurement')
    # subprocess uses preexec_fn for RLIMITs. Sample on the waiting thread.
    with Evidence(args.evidence, 'native-limits', sample_interval=None) as evidence:
        evidence.group = process_cgroup(os.getpid())
        return run_cases(binary, evidence)


def create_sparse_session(work):
    sessions = work / 'sessions'
    sessions.mkdir(mode=0o700)
    with (sessions / 'sess_01234567890123456789012345678901').open('wb') as sparse:
        sparse.truncate(17 * 1024 * 1024)
    return sessions


def run_cases(binary, evidence):
    binary_sha256 = hashlib.sha256(binary.read_bytes()).hexdigest()
    evidence.mark('artifact', sha256=binary_sha256)
    results = []
    with tempfile.TemporaryDirectory(prefix='phc-native-') as temp:
        work = Path(temp)
        for name, (source, expected) in CASES.items():
            code = source
            if name == 'session-sparse':
                create_sparse_session(work)
                code = "ini_set('session.save_path', 'sessions');" + code
            fixture = work / 'case.php'
            fixture.write_text('<?php ' + code)
            evidence.mark('case_start', case=name)
            start = time.monotonic()
            next_sample = start + 2
            with (work / 'stdout').open('wb') as out, (work / 'stderr').open('wb') as err:
                child = subprocess.Popen([str(binary), 'run', '--timeout', '10', '--memory-mb', '32', str(fixture)],
                    cwd=work, stdout=out, stderr=err, preexec_fn=child_limits,
                    start_new_session=True, env={'PATH': os.defpath, 'LANG': 'C.UTF-8'})
                timed_out = False
                while True:
                    finished, status, usage = os.wait4(child.pid, os.WNOHANG)
                    if finished:
                        child.returncode = os.waitstatus_to_exitcode(status)
                        exit_code = 'wall-limit' if timed_out else child.returncode
                        rss = usage.ru_maxrss
                        break
                    now = time.monotonic()
                    if evidence.path and now >= next_sample:
                        status = read(f'/proc/{child.pid}/status') or ''
                        rss = next((int(line.split()[1]) for line in status.splitlines() if line.startswith('VmRSS:')), None)
                        evidence.mark('case_running', case=name, rss_kib=rss)
                        next_sample = now + 2
                    if not timed_out and now - start > 20:
                        os.killpg(child.pid, signal.SIGKILL)
                        timed_out = True
                    time.sleep(0.02)
            actual = (work / 'stdout').read_text(errors='replace')
            results.append({'case': name, 'adapter_sha256': hashlib.sha256(code.encode()).hexdigest(),
                'elapsed_seconds': round(time.monotonic() - start, 3), 'peak_rss_kib': rss,
                'exit': exit_code, 'matches_expected': exit_code == 0 and actual == expected})
            evidence.mark('case_complete', **results[-1])
    passed = all(result['matches_expected'] for result in results)
    evidence.mark('pass' if passed else 'fail')
    print(json.dumps({'schema': 1, 'binary_sha256': binary_sha256,
        'platform': 'Linux', 'bounds': {'address_space_mib': 512, 'cpu_seconds': 15,
        'wall_seconds': 20, 'file_mib': 20, 'open_files': 128}, 'results': results}, indent=2))
    return 0 if passed else 1


def request_case(port, path, max_body=4096):
    connection = http.client.HTTPConnection('127.0.0.1', port, timeout=12)
    try:
        connection.request('GET', path)
        response = connection.getresponse()
        body = response.read(max_body + 1)
        return response.status, body
    finally:
        connection.close()


def wait_for_port(process, log_path):
    deadline = time.monotonic() + 10
    while process.poll() is None and time.monotonic() < deadline:
        match = re.search(rb' on http://127\.0\.0\.1:(\d+)', log_path.read_bytes())
        if match:
            return int(match[1])
        time.sleep(0.025)
    raise RuntimeError('supervised adapter server did not start')


def run_http_cases(binary, evidence, rounds):
    binary_sha256 = hashlib.sha256(binary.read_bytes()).hexdigest()
    evidence.mark('artifact', sha256=binary_sha256)
    group = evidence.group
    results = []
    with tempfile.TemporaryDirectory(prefix='phc-native-http-') as temp:
        root = Path(temp)
        public = root / 'public'
        public.mkdir()
        create_sparse_session(root)
        for name, (code, _) in CASES.items():
            (public / f'{name}.php').write_text('<?php ' + code)
        (public / 'worker.php').write_text('<?php echo getmypid();')
        config = root / 'phc.toml'
        config.write_text(f"""
[http]
listen = "127.0.0.1:0"
document_root = "public"
[runtime]
workers = 1
backend = "supervised"
[supervision]
cgroup = {json.dumps(str(group))}
memory_mb = 96
[limits]
request_timeout_secs = 10
request_memory_mb = 32
[php.session]
save_path = "sessions"
""")
        log_path = root / 'server.log'
        evidence.mark('server_start')
        with log_path.open('wb') as log:
            server = subprocess.Popen([binary, 'serve', config], stdout=log, stderr=log)
            try:
                port = wait_for_port(server, log_path)
                leaf, = group.glob('phc-worker-*')
                status, original_pid = request_case(port, '/worker.php')
                assert status == 200 and original_pid.isdigit()
                for round_number in range(1, rounds + 1):
                    evidence.mark('round_start', round=round_number)
                    run_http_round(port, leaf, original_pid, round_number, results, evidence)
            finally:
                server.terminate()
                try:
                    server.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    server.kill()
                    server.wait(timeout=5)
        clean = server.returncode == 0 and not list(group.glob('phc-worker-*'))
    passed = clean and all(r['matches_expected'] and r['healthy_worker_preserved']
                           and r['worker']['events'].get('oom_kill') == 0 for r in results)
    evidence.mark('pass' if passed else 'fail')
    print(json.dumps({
        'schema': 1, 'binary_sha256': binary_sha256, 'platform': 'Linux',
        'execution': 'supervised-http', 'rounds': rounds, 'shutdown_clean': clean,
        'bounds': {'worker_mib': 96, 'php_mib': 32, 'request_wall_seconds': 10},
        'results': results,
    }, indent=2))
    return 0 if passed else 1


def run_http_round(port, leaf, original_pid, round_number, results, evidence):
    for name, (code, expected) in CASES.items():
        evidence.mark('case_start', case=name, round=round_number)
        start = time.monotonic()
        status, body = request_case(port, f'/{name}.php')
        elapsed = round(time.monotonic() - start, 3)
        recovery = request_case(port, '/worker.php')
        worker = group_memory(leaf, include_processes=True)
        result = {
            'case': name,
            'round': round_number,
            'adapter_sha256': hashlib.sha256(code.encode()).hexdigest(),
            'elapsed_seconds': elapsed,
            'status': status,
            'healthy_worker_preserved': recovery == (200, original_pid),
            'worker': worker,
            'matches_expected': status == 200 and body == expected.encode(),
        }
        results.append(result)
        evidence.mark('case_complete', **result)


if __name__ == '__main__':
    raise SystemExit(main())
