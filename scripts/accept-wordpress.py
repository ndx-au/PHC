#!/usr/bin/env python3
"""Fresh stock WordPress browser/API acceptance with owned disposable resources.

Stdout contains only a public-safe JSON result. Private logs/screenshots remain
under a mode-0700 ignored fixture when --keep-failed is selected. Assertions are
never retried; browser locator waiting and service readiness are bounded.
"""
import argparse
import asyncio
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import socket
import struct
import subprocess
import time
import traceback
from urllib.parse import parse_qs, urlsplit
import zlib

REPO = Path(__file__).resolve().parent.parent
def load_module(name, filename):
    spec = importlib.util.spec_from_file_location(name, REPO / 'scripts' / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


fixture = load_module('wordpress_fixture', 'wordpress-fixture.py')
validation = load_module('validation_evidence', 'validation_evidence.py')


class CheckFailed(Exception):
    pass


def require(condition, message):
    if not condition:
        raise CheckFailed(message)


def png():
    def chunk(kind, data):
        return struct.pack('!I', len(data)) + kind + data + struct.pack('!I', zlib.crc32(kind + data))
    return (b'\x89PNG\r\n\x1a\n'
            + chunk(b'IHDR', struct.pack('!2I5B', 2, 2, 8, 6, 0, 0, 0))
            + chunk(b'IDAT', zlib.compress((b'\0' + b'\x20\x80\xc0\xff' * 2) * 2))
            + chunk(b'IEND', b''))


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def is_post_save(response, post_id):
    url = urlsplit(response.url)
    route = parse_qs(url.query).get('rest_route', [url.path])[0].rstrip('/')
    return (response.request.method in ['POST', 'PUT', 'PATCH']
            and route.endswith('/wp/v2/posts/' + str(post_id)))


def write_evidence(path, encoded):
    # A later attempt must not overwrite evidence of an earlier failure.
    with path.open('x') as stream:
        stream.write(encoded)


def provenance(binary):
    def git(*args):
        return subprocess.check_output(['git', *args], cwd=REPO)
    return {'revision': git('rev-parse', 'HEAD').decode().strip(),
            'tracked_diff_sha256': hashlib.sha256(git('diff', '--binary', 'HEAD')).hexdigest(),
            'runner_sha256': sha(Path(__file__)), 'lock_sha256': sha(REPO / 'Cargo.lock'),
            'binary_sha256': sha(binary)}


class Server:
    def __init__(self, root, binary, reference, document_root='public', memory_mb=256, supervised_cgroup=None, supervised_workers=2, supervised_memory_mb=768):
        require(document_root in ['public', 'web'], 'unsupported fixture document root')
        self.root, self.binary, self.reference = root, binary, reference
        self.document_root = document_root
        self.memory_mb = memory_mb
        self.supervised_cgroup = supervised_cgroup
        self.supervised_workers = supervised_workers
        self.supervised_memory_mb = supervised_memory_mb
        self.process = None
        self.log = None
        self.base = None

    async def start(self):
        self.log = open(self.root / 'server.log', 'ab', buffering=0)
        env = dict(os.environ)
        if self.reference:
            if self.base:
                port = urlsplit(self.base).port
            else:
                with socket.socket() as listener:
                    listener.bind(('127.0.0.1', 0))
                    port = listener.getsockname()[1]
            self.base = f'http://127.0.0.1:{port}'
            # Drupal's stock router documents the built-in server as single-threaded.
            # Multi-worker mode races Twig/file caches and 500s after restart.
            if self.document_root != 'web':
                env['PHP_CLI_SERVER_WORKERS'] = '4'
            sessions = self.root / 'reference-sessions'
            sessions.mkdir(mode=0o700, exist_ok=True)
            # The stock front controller handles pretty permalinks; PHP serves
            # existing static files itself with this router expression.
            router = self.root / self.document_root / '.ht.router.php' if self.document_root == 'web' else self.root / 'reference-router.php'
            if self.document_root == 'web':
                require(router.is_file(), 'stock Drupal reference router missing')
            elif not router.exists():
                fixture.write_private(router, "<?php $p=parse_url($_SERVER['REQUEST_URI'], PHP_URL_PATH); $f=__DIR__.'/{docroot}'.$p; if(is_file($f) || is_dir($f)) return false; require __DIR__.'/{docroot}/index.php';\n".replace('{docroot}', self.document_root))
            docroot = self.root / self.document_root
            if self.document_root == 'web':
                # Drupal Twig registers extension template namespaces as
                # cwd-relative paths. Run from the document root so those
                # resolutions survive process recycle.
                args = [str(self.binary), '-d', 'sendmail_path=/bin/false', '-d', f'memory_limit={self.memory_mb}M',
                        '-d', f'session.save_path={sessions}',
                        '-S', f'127.0.0.1:{port}', '-t', str(docroot), str(docroot / '.ht.router.php')]
                server_cwd = docroot
            else:
                args = [str(self.binary), '-d', 'sendmail_path=/bin/false', '-d', f'memory_limit={self.memory_mb}M',
                        '-d', f'session.save_path={sessions}',
                        '-S', f'127.0.0.1:{port}', '-t', str(docroot), str(router)]
                server_cwd = self.root
        else:
            listen = urlsplit(self.base).netloc if self.base else '127.0.0.1:0'
            config = self.root / 'phc.toml'
            args = [str(self.binary), 'serve', str(config), '--listen', listen]
            if self.supervised_cgroup:
                # Keep the original fixture config and relative paths intact.
                text = config.read_text()
                require(text.count('[runtime]') == 1, 'fixture missing unique runtime section')
                settings = f'[supervision]\ncgroup = {json.dumps(str(self.supervised_cgroup))}\nmemory_mb = {self.supervised_memory_mb}'
                supervised = config.with_name('supervised.toml')
                if not supervised.exists():
                    text = re.sub(r'^workers\s*=.*$', f'workers = {self.supervised_workers}', text, flags=re.MULTILINE)
                    fixture.write_private(supervised, text.replace('[runtime]', '[runtime]\nbackend = "supervised"', 1) + f'\n{settings}\n')
                args = [str(self.binary), 'serve', str(supervised), '--listen', listen]
            server_cwd = self.root
        offset = self.log.tell()
        self.process = await asyncio.create_subprocess_exec(
            *args, cwd=server_cwd, env=env, stdout=self.log, stderr=self.log, start_new_session=True)
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            require(self.process.returncode is None, 'server exited during startup')
            with (self.root / 'server.log').open('rb') as log:
                log.seek(offset)
                startup = log.read()
            if not self.reference:
                match = re.search(rb'on http://(127\.0\.0\.1:\d+)', startup)
                if match:
                    self.base = 'http://' + match[1].decode()
                    return
            else:
                # Observe our child's successful bind before making any HTTP
                # requests; an unrelated listener winning the port is a failure.
                if b'Development Server (' not in startup or b') started' not in startup:
                    await asyncio.sleep(0.1)
                    continue
                try:
                    connection = await asyncio.open_connection('127.0.0.1', port)
                    connection[1].close()
                    await connection[1].wait_closed()
                    return
                except OSError:
                    pass
            await asyncio.sleep(0.1)
        raise CheckFailed('server startup deadline exceeded')

    async def stop(self):
        if self.process is not None:
            try:
                os.killpg(self.process.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                await asyncio.wait_for(self.process.wait(), 15)
            except asyncio.TimeoutError:
                os.killpg(self.process.pid, signal.SIGKILL)
                await self.process.wait()
            self.process = None
        if self.log:
            self.log.close()
            self.log = None


async def exercise(args, root, evidence, journal):
    from playwright.async_api import async_playwright, expect

    server = Server(root, args.binary, args.reference, supervised_cgroup=args.supervised_cgroup,
                    supervised_workers=args.supervised_workers, supervised_memory_mb=args.supervised_memory_mb)
    def stage(name):
        evidence['stage'] = name
        journal.mark(name)

    stage('startup')
    try:
        journal.mark('http_startup')
        await server.start()
        async with async_playwright() as playwright:
            browser = await playwright.chromium.launch()
            evidence['browser'] = browser.version
            context = await browser.new_context(base_url=server.base)
            context.set_default_timeout(120000)
            context.set_default_navigation_timeout(180000)
            failures = []
            network = []
            def observe(response):
                url = urlsplit(response.url)
                entry = {'status': response.status, 'method': response.request.method,
                         'path': url.path, 'route': parse_qs(url.query).get('rest_route', [None])[0]}
                network.append(entry)
                if response.status >= 500:
                    failures.append(entry)
            context.on('response', observe)

            async def local_only(route):
                if route.request.url.startswith(server.base + '/'):
                    await route.continue_()
                else:
                    await route.abort()
            await context.route('**/*', local_only)
            page = await context.new_page()
            page_errors = []
            page.on('pageerror', lambda error: page_errors.append(str(error)))

            def passed(name, kind):
                if failures:
                    fixture.write_private(root / 'browser-errors.json', json.dumps(failures, indent=2))
                require(not failures, 'browser received an unexpected server error')
                evidence['checks'].append({'name': name, 'kind': kind, 'passed': True})
                journal.mark('check_passed', check=name)
                status = root / 'status.json'
                status.write_text(json.dumps(evidence, indent=2))

            async def goto(path):
                response = await page.goto(server.base + path, wait_until='domcontentloaded')
                require(response is not None and response.status == 200, 'page navigation failed')

            async def api(method, path, expected=200, **kwargs):
                response = await context.request.fetch(server.base + path, method=method, timeout=180000, **kwargs)
                if response.status != expected:
                    # Include failed response bodies only in the ignored private
                    # fixture, never in public JSON or command error messages.
                    debug = root / ('api-failure-' + secrets.token_hex(4) + '.body')
                    fixture.write_private(debug, await response.text())
                require(response.status == expected, f'API expected {expected}, received {response.status}')
                return response

            stage('web-install')
            await goto('/wp-admin/install.php?step=1')
            await page.wait_for_load_state('load')
            await expect(page.locator('#user_login')).to_be_visible()
            password = secrets.token_urlsafe(24)
            await page.locator('#weblog_title').fill('PHC disposable acceptance')
            await page.locator('#user_login').fill('phcadmin')
            await page.locator('#pass1').fill(password)
            # The second password field is deliberately hidden by stock JS.
            await page.locator('#pass2').evaluate('(element, value) => element.value = value', password)
            await page.locator('#admin_email').fill('admin@example.com')
            async with page.expect_navigation(wait_until='domcontentloaded'):
                await page.locator('#setup input[type=submit]').click()
            await expect(page.get_by_role('heading', name='Success!', exact=True)).to_be_visible()
            passed('fresh-web-install', 'browser')

            stage('login')
            await goto('/wp-login.php')
            await page.wait_for_load_state('load')
            # Stock WordPress schedules autofocus after 200 ms. Wait for that
            # state before typing so it cannot steal focus during password fill.
            await expect(page.locator('#user_login')).to_be_focused()
            await page.locator('#user_login').fill('phcadmin')
            await page.locator('#user_pass').fill(password)
            await page.locator('#wp-submit').click()
            fixture.write_private(root / 'login-result.html', await page.content())
            await page.wait_for_url('**/wp-admin/**', wait_until='domcontentloaded', timeout=30000)
            await expect(page.locator('#adminmenu')).to_be_visible()
            passed('login-dashboard', 'browser')
            nonce_response = await api('GET', '/wp-admin/admin-ajax.php?action=rest-nonce')
            nonce = (await nonce_response.text()).strip()
            require(bool(re.fullmatch('[a-zA-Z0-9]{10}', nonce)), 'missing REST nonce')
            headers = {'X-WP-Nonce': nonce}

            stage('nonce-rejection')
            await api('POST', '/?rest_route=/wp/v2/posts', expected=403,
                      headers={'X-WP-Nonce': 'invalid'}, data={'title': 'must not publish', 'status': 'publish'})
            passed('invalid-rest-nonce-denied', 'api')

            stage('rest-publish')
            response = await api('POST', '/?rest_route=/wp/v2/posts', expected=201, headers=headers,
                                 data={'title': 'PHC acceptance post', 'slug': 'phc-acceptance-post',
                                       'content': '<!-- wp:paragraph --><p>PHC persisted body</p><!-- /wp:paragraph -->', 'status': 'publish'})
            post = await response.json()
            require(post.get('status') == 'publish', 'REST post was not published')
            post_id = post['id']
            passed('rest-create-publish', 'api')

            stage('media-first-and-concurrent')
            async def upload(index):
                response = await api('POST', '/?rest_route=/wp/v2/media', expected=201, headers=headers,
                                     multipart={'file': {'name': f'phc-upload-{index}.png',
                                                         'mimeType': 'image/png', 'buffer': png()}})
                media = await response.json()
                require(media.get('mime_type') == 'image/png', 'media MIME mismatch')
                return media
            media = [await upload(0)]
            uploads = [asyncio.create_task(upload(i)) for i in range(1, 3)]
            try:
                media.extend(await asyncio.gather(*uploads))
            finally:
                for task in uploads:
                    if not task.done():
                        task.cancel()
                await asyncio.gather(*uploads, return_exceptions=True)
            require(len({item['id'] for item in media}) == 3, 'media IDs are not distinct')
            for item in media:
                url = urlsplit(item['source_url'])
                require(url.netloc == urlsplit(server.base).netloc, 'media URL is outside the fixture')
                stored = await api('GET', url.path)
                require(await stored.body() == png(), 'uploaded media bytes differ')
            passed('first-and-concurrent-media-persistence', 'api')

            stage('browser-editor-save')
            await goto(f'/wp-admin/post.php?post={post_id}&action=edit')
            try:
                await page.wait_for_function("!!document.querySelector('.editor-post-title__input, iframe[name=\"editor-canvas\"]')")
                title = page.locator('.editor-post-title__input')
                if not await title.count():
                    title = page.frame_locator('iframe[name="editor-canvas"]').locator('.editor-post-title__input')
                await expect(title).to_be_visible(timeout=120000)
                # Dismiss the stock first-run welcome dialog after the editor
                # has mounted, without suppressing any application assertions.
                welcome = page.get_by_role('dialog').get_by_role('button', name=re.compile('^Close( dialog)?$'))
                if await welcome.count() and await welcome.first.is_visible():
                    await welcome.first.click()
                await title.fill('PHC browser saved title')
                save = page.get_by_role('button', name=re.compile('^(Save|Update)$')).first
                async with page.expect_response(lambda r: is_post_save(r, post_id)) as saving:
                    await save.click()
                require((await saving.value).status == 200, 'browser editor save failed')
            except Exception:
                fixture.write_private(root / 'editor-network.json', json.dumps(network, indent=2))
                fixture.write_private(root / 'editor-js-errors.json', json.dumps(page_errors, indent=2))
                fixture.write_private(root / 'editor-failure.html', await page.content())
                fixture.write_private(root / 'editor-frames.json', json.dumps([
                    {'name': frame.name, 'html': await frame.content()} for frame in page.frames]))
                await page.screenshot(path=str(root / 'editor-failure.png'), timeout=10000)
                raise
            response = await api('GET', f'/?rest_route=/wp/v2/posts/{post_id}', headers=headers)
            require((await response.json())['title']['rendered'] == 'PHC browser saved title', 'editor change not persisted')
            passed('block-editor-save', 'browser')

            stage('browser-media-upload')
            await goto('/wp-admin/media-new.php')
            async with page.expect_response(lambda r: '/wp-admin/async-upload.php' in r.url and r.request.method == 'POST') as uploading:
                async with page.expect_file_chooser() as choosing:
                    await page.get_by_role('button', name='Select Files', exact=True).click()
                chooser = await choosing.value
                await chooser.set_files({'name': 'phc-browser-upload.png', 'mimeType': 'image/png', 'buffer': png()})
            require((await uploading.value).status == 200, 'browser media upload failed')
            await expect(page.locator('#media-items')).to_contain_text('phc-browser-upload.png')
            response = await api('GET', '/?rest_route=/wp/v2/media&search=phc-browser-upload', headers=headers)
            found = await response.json()
            require(len(found) == 1 and found[0]['mime_type'] == 'image/png', 'browser upload not persisted')
            stored = await api('GET', urlsplit(found[0]['source_url']).path)
            require(await stored.body() == png(), 'browser-uploaded media bytes differ')
            media.extend(found)
            passed('media-upload-through-browser', 'browser-and-api')

            stage('permalinks')
            await goto('/wp-admin/options-permalink.php')
            await page.locator('#custom_selection').check()
            await page.locator('#permalink_structure').fill('/%postname%/')
            async with page.expect_navigation(wait_until='domcontentloaded'):
                await page.locator('#submit').click()
            await expect(page.locator('#permalink_structure')).to_have_value('/%postname%/')
            public = await api('GET', '/phc-acceptance-post/')
            body = await public.text()
            require('PHC browser saved title' in body and 'PHC persisted body' in body, 'public post content mismatch')
            passed('permalink-public-content', 'browser-and-api')

            stage('restart-persistence')
            old_base = server.base
            await server.stop()
            await server.start()
            # WordPress stores its origin in the disposable database. Reuse the
            # established listener on restart rather than rewriting application state.
            require(server.base == old_base, 'restart changed the application origin')
            await goto('/wp-admin/')
            await expect(page.locator('#adminmenu')).to_be_visible()
            public = await api('GET', '/phc-acceptance-post/')
            require('PHC browser saved title' in await public.text(), 'post did not survive restart')
            for item in media:
                stored = await api('GET', urlsplit(item['source_url']).path)
                require(await stored.body() == png(), 'media did not survive restart')
            passed('restart-session-content-media', 'browser-and-api')

            stage('logout')
            await goto('/wp-admin/profile.php')
            logout = await page.locator('#wp-admin-bar-logout a').get_attribute('href')
            require(logout is not None, 'logout link missing')
            await page.goto(logout, wait_until='domcontentloaded')
            await page.goto(server.base + '/wp-admin/', wait_until='domcontentloaded')
            require(urlsplit(page.url).path.endswith('/wp-login.php'), 'logged-out admin request was accepted')
            await api('POST', '/?rest_route=/wp/v2/posts', expected=401,
                      data={'title': 'must not publish', 'status': 'publish'})
            passed('logout-and-unauthorised-denial', 'browser-and-api')
            await browser.close()
    except Exception:
        # Never publish exception strings: browser errors can embed tokens or
        # request headers. Keep detailed debugging in the private fixture only.
        fixture.write_private(root / 'failure.txt', traceback.format_exc())
        raise
    finally:
        await server.stop()


def cleanup(root):
    root = fixture.fixture_root(root, '')
    marker = root / '.fixture.json'
    if not root.exists():
        return
    require(marker.is_file() and not marker.is_symlink(), 'cleanup ownership marker missing')
    state = json.loads(marker.read_text())
    require(state.get('owner') == fixture.OWNER, 'cleanup fixture ownership mismatch')
    fixture.remove_owned(state)


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--engine', choices=['mariadb', 'mysql'], default='mariadb')
    parser.add_argument('--reference', action='store_true', help='Use a separate native PHP 8.4 installation/database')
    parser.add_argument('--binary', type=Path, help='Exact PHC binary, or PHP binary with --reference')
    parser.add_argument('--supervised-memory-mb', type=int, default=768)
    parser.add_argument('--supervised-workers', type=int, default=2)
    parser.add_argument('--supervised-cgroup', type=Path, help='Enable the PHC worker pilot under this delegated cgroup')
    parser.add_argument('--archive', type=Path)
    parser.add_argument('--keep-failed', action='store_true', help='Keep private logs/application tree after failure; database is still removed')
    parser.add_argument('--output', type=Path, help='Write public-safe JSON evidence as well as stdout')
    parser.add_argument('--evidence-log', type=Path, help='Durable stage and memory JSONL log')
    args = parser.parse_args()
    if not 32 <= args.supervised_memory_mb <= 4096:
        parser.error('--supervised-memory-mb must be 32..4096')
    if not 1 <= args.supervised_workers <= 128:
        parser.error('--supervised-workers must be 1..128')
    if args.supervised_cgroup and args.reference:
        parser.error('--supervised-cgroup requires PHC')
    if args.output and args.output.exists():
        parser.error('--output must name a new evidence file for each attempt')
    lane = 'wordpress-' + args.engine
    with validation.Evidence(args.evidence_log, lane) as journal:
        journal.group = args.supervised_cgroup or validation.process_cgroup(os.getpid())
        return await run(args, journal)


async def run(args, journal):
    task = asyncio.current_task()
    for sig in [signal.SIGINT, signal.SIGTERM]:
        asyncio.get_running_loop().add_signal_handler(sig, task.cancel)
    args.binary = (args.binary or (Path(shutil.which('php') or 'php') if args.reference else REPO / 'target/release/phc')).resolve(strict=True)
    if args.reference:
        require(subprocess.check_output([str(args.binary), '-r', 'echo PHP_MAJOR_VERSION,".",PHP_MINOR_VERSION;']) == b'8.4', 'reference requires PHP 8.4')
    evidence = {'schema': 1, 'application': 'wordpress', 'engine': args.engine,
                'runtime': 'php-reference' if args.reference else 'phc', 'checks': [],
                'provenance': provenance(args.binary), 'passed': False, 'cleanup_passed': False}
    if args.supervised_cgroup:
        evidence['execution'] = {'backend': 'supervised', 'workers': args.supervised_workers, 'worker_memory_mb': args.supervised_memory_mb}
    root = REPO / 'scratch' / ('wordpress-acceptance-' + secrets.token_hex(12))
    root.parent.mkdir(exist_ok=True)
    fixture.fixture_root(root, '')
    started = time.monotonic()
    try:
        evidence['stage'] = 'provision'
        journal.mark('provision', fixture_directory=root.name,
                     binary_sha256=evidence['provenance']['binary_sha256'],
                     revision=evidence['provenance']['revision'])
        args_list = [os.sys.executable, str(REPO / 'scripts/wordpress-fixture.py'),
                     '--engine', args.engine, '--root', str(root)]
        if args.reference:
            args_list.append('--reference')
        if args.archive:
            args_list += ['--archive', str(args.archive)]
        # Provisioning can take minutes; asyncio keeps signal handling available.
        process = await asyncio.create_subprocess_exec(*args_list, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                                       start_new_session=True)
        try:
            require(await asyncio.wait_for(process.wait(), 900) == 0, 'fixture provisioning failed')
        finally:
            if process.returncode is None:
                os.killpg(process.pid, signal.SIGTERM)
                try:
                    await asyncio.wait_for(process.wait(), 10)
                except asyncio.TimeoutError:
                    os.killpg(process.pid, signal.SIGKILL)
                    await process.wait()
        state = json.loads((root / '.fixture.json').read_text())
        evidence['fixture'] = {k: state[k] for k in ['version', 'archive_sha256', 'image']}
        if args.evidence_log and state.get('container'):
            pid = subprocess.check_output(
                ['docker', 'inspect', '--format={{.State.Pid}}', state['container']], timeout=5)
            journal.database = validation.process_cgroup(int(pid))
        journal.mark('fixture_ready')
        await exercise(args, root, evidence, journal)
        evidence['passed'] = True
        evidence['stage'] = 'complete'
    except Exception as error:
        evidence['error_type'] = type(error).__name__
    except asyncio.CancelledError:
        evidence['error_type'] = 'CancelledError'
    finally:
        journal.mark('cleanup', prior_stage=evidence.get('stage'))
        try:
            cleanup(root)
            evidence['cleanup_passed'] = True
            if root.exists() and (evidence['passed'] or not args.keep_failed):
                shutil.rmtree(root)
        except Exception as error:
            evidence['passed'] = False
            evidence['cleanup_error_type'] = type(error).__name__
    journal.mark('pass' if evidence['passed'] else 'fail',
                 result_stage=evidence.get('stage'), error_type=evidence.get('error_type'))
    evidence['elapsed_seconds'] = round(time.monotonic() - started, 3)
    encoded = json.dumps(evidence, indent=2) + '\n'
    if args.output:
        write_evidence(args.output, encoded)
    print(encoded, end='')
    return 0 if evidence['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(asyncio.run(main()))
