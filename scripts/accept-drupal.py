#!/usr/bin/env python3
"""Fresh Drupal standard-profile browser acceptance on owned SQLite/PostgreSQL.

Only public-safe JSON is printed. Private diagnostic pages/screenshots stay in
an ignored owned tree with --keep-failed. Every assertion runs once.
"""
import argparse
import asyncio
import importlib.util
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import subprocess
import time
import traceback
from urllib.parse import urlsplit

REPO = Path(__file__).resolve().parent.parent


def module(name, filename):
    spec = importlib.util.spec_from_file_location(name, REPO / 'scripts' / filename)
    result = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(result)
    return result


fixture = module('drupal_fixture', 'drupal-fixture.py')
common = module('wordpress_acceptance_common', 'accept-wordpress.py')
require = common.require


def field(page, name):
    # JSON escaping also provides a correctly quoted CSS attribute string for
    # Drupal's namespace/backslash and bracketed Form API field names.
    return page.locator('[name=' + json.dumps(name) + ']')


async def run_until_error(coroutine, failed):
    scenario = asyncio.create_task(coroutine)
    watcher = asyncio.create_task(failed.wait())
    try:
        done, _ = await asyncio.wait([scenario, watcher], return_when=asyncio.FIRST_COMPLETED)
        require(watcher not in done, 'browser received a server error')
        return await scenario
    finally:
        for task in [scenario, watcher]:
            if not task.done():
                task.cancel()
        await asyncio.gather(scenario, watcher, return_exceptions=True)


async def exercise(args, root, evidence, journal):
    from playwright.async_api import async_playwright, expect

    server = common.Server(root, args.binary, args.reference, document_root='web', memory_mb=512,
                           supervised_cgroup=args.supervised_cgroup, supervised_workers=args.supervised_workers,
                           supervised_memory_mb=args.supervised_memory_mb)
    page = None
    evidence['stage'] = 'startup'
    def stage(name):
        evidence['stage'] = name
        journal.mark(name)
        (root / 'status.json').write_text(json.dumps(evidence, indent=2))

    try:
        journal.mark('http_startup')
        await server.start()
        async with async_playwright() as playwright:
            browser = await playwright.chromium.launch()
            evidence['browser'] = browser.version
            context = await browser.new_context(base_url=server.base)
            context.set_default_timeout(120000)
            context.set_default_navigation_timeout(930000)
            failures = []
            failed = asyncio.Event()
            network = []
            installer_responses = 0
            last_installer_note = None

            def observe(response):
                nonlocal installer_responses, last_installer_note
                entry = {'status': response.status, 'method': response.request.method,
                         'path': urlsplit(response.url).path}
                network.append(entry)
                if entry['path'] == '/core/install.php':
                    installer_responses += 1
                    now = time.monotonic()
                    if (last_installer_note is None or now - last_installer_note >= 10
                            or response.status >= 500):
                        journal.note('installer_response', status=response.status,
                                     total_responses=installer_responses)
                        last_installer_note = now
                if response.status >= 500:
                    failures.append(entry)
                    failed.set()
            context.on('response', observe)
            async def local_only(route):
                if route.request.url.startswith(server.base + '/'):
                    await route.continue_()
                else:
                    await route.abort()
            await context.route('**/*', local_only)
            page = await context.new_page()

            def passed(name, kind='browser'):
                if failures:
                    fixture.write_private(root / 'browser-errors.json', json.dumps(failures, indent=2))
                require(not failures, 'browser received a server error')
                evidence['checks'].append({'name': name, 'kind': kind, 'passed': True})
                journal.mark('check_passed', check=name)
                (root / 'status.json').write_text(json.dumps(evidence, indent=2))

            async def goto(path, expected=200):
                response = await page.goto(server.base + path, wait_until='domcontentloaded')
                require(response is not None and response.status == expected, 'unexpected page status')

            async def submit(button, timeout=600000):
                # PHC form POSTs (install configure, content-type create) can run
                # for minutes. Playwright's locator.click still waits for the
                # following navigation even with no_wait_after; fire a DOM click
                # so only expect_navigation enforces the long timeout.
                # Use domcontentloaded (not commit): field-UI pages put a blocking
                # header script before <body>, so commit alone can leave Save
                # missing until that asset finishes under PHC's worker pool.
                await expect(button).to_be_enabled(timeout=120000)
                async with page.expect_navigation(wait_until='domcontentloaded', timeout=timeout) as navigating:
                    await button.evaluate('element => element.click()')
                response = await navigating.value
                require(response is not None and response.status < 500, 'form submission failed')
                await page.wait_for_load_state('domcontentloaded')
                return response

            async def fill_body(text):
                format_select = field(page, 'field_body[0][format]')
                await expect(format_select).to_be_attached()
                if await format_select.evaluate("element => element.tagName === 'SELECT'"):
                    await format_select.select_option('basic_html')
                editor = page.locator('.ck-editor__editable[contenteditable=true]')
                await expect(editor).to_be_visible(timeout=120000)
                await editor.fill(text)

            async def create_type(label, machine_name):
                await goto('/admin/structure/types/add')
                await field(page, 'name').fill(label)
                await page.get_by_role('button', name='Edit machine name', exact=True).click()
                await field(page, 'type').fill(machine_name)
                await submit(page.get_by_role('button', name='Save and manage fields', exact=True))
                await goto('/admin/structure/types')
                await expect(page.locator('body')).to_contain_text(label)
                paths = await page.locator('a[href]').evaluate_all('elements => elements.map(element => new URL(element.href).pathname)')
                require('/admin/structure/types/manage/' + machine_name in paths,
                        'new content type missing from overview')

            async def scenario():
                try:
                    stage('web-install-database')
                    await goto('/core/install.php?langcode=en&profile=standard')
                    # Optional warnings can be acknowledged through the stock UI;
                    # actual requirements errors must not be bypassed.
                    continue_link = page.get_by_role('link', name=re.compile('continue anyway', re.I))
                    if await continue_link.count():
                        await continue_link.click()
                    await expect(page.locator('#install-settings-form')).to_be_visible(timeout=120000)
                    namespace = r'Drupal\sqlite\Driver\Database\sqlite' if args.backend == 'sqlite' else r'Drupal\pgsql\Driver\Database\pgsql'
                    driver = page.locator('input[name="driver"][value=' + json.dumps(namespace) + ']')
                    if await driver.is_enabled():
                        await driver.check()
                    else:
                        require(await driver.is_checked(), 'selected database driver unavailable')
                    if args.backend == 'sqlite':
                        # Relative to the document root. Absolute host paths are
                        # re-rooted under web/ by PHC's sandbox and open the wrong file.
                        await field(page, namespace + '[database]').fill(
                            'sites/default/files/.ht.sqlite')
                    else:
                        database = json.loads((root / 'database.json').read_text())
                        for name in ['database', 'username', 'password']:
                            await field(page, namespace + '[' + name + ']').fill(database[name])
                        host = field(page, namespace + '[host]')
                        if not await host.is_visible():
                            details = host.locator('xpath=ancestor::details').last
                            await details.locator('summary').click()
                        await host.fill(database['host'])
                        await field(page, namespace + '[port]').fill(str(database['port']))
                    fixture.write_private(root / 'database-form.html', await page.content())
                    # PHC SQLite schema bootstrap is slow relative to the PHP
                    # reference; allow the install POST to finish.
                    await submit(page.get_by_role('button', name='Save and continue', exact=True),
                                 timeout=600000)
                    stage('web-install-standard-profile')
                    # The real browser executes Drupal's batch progress requests.
                    # Polling application progress is not retrying a failed test.
                    await expect(page.locator('#install-configure-form')).to_be_visible(timeout=1800000)
                    stage('web-install-configure-site')
                    password = secrets.token_urlsafe(24)
                    for name, value in {'site_name': 'PHC disposable acceptance', 'site_mail': 'site@example.com',
                                        'account[name]': 'phcadmin', 'account[mail]': 'admin@example.com',
                                        'account[pass][pass1]': password, 'account[pass][pass2]': password}.items():
                        await field(page, name).fill(value)
                    timezone = field(page, 'date_default_timezone')
                    if await timezone.count():
                        await timezone.select_option('UTC')
                    for name in ['enable_update_status_emails', 'enable_update_status_module']:
                        checkbox = field(page, name)
                        if await checkbox.count() and await checkbox.is_checked():
                            await checkbox.uncheck()
                    # Site configuration writes roles/users and rebuilds the
                    # container; allow the same headroom as database setup.
                    await submit(page.get_by_role('button', name='Save and continue', exact=True),
                                 timeout=600000)
                    require(urlsplit(page.url).path == '/', 'installer did not reach the site')
                    passed('fresh-standard-web-install')

                    async def logout():
                        await goto('/user/logout/confirm')
                        await submit(page.get_by_role('button', name='Log out', exact=True))
                        require(urlsplit(page.url).path == '/', 'logout did not reach front page')

                    stage('anonymous-and-login')
                    await logout()
                    await goto('/')
                    await expect(page.locator('body')).to_contain_text('PHC disposable acceptance')
                    await goto('/user/login')
                    await field(page, 'name').fill('phcadmin')
                    await field(page, 'pass').fill(password)
                    await submit(page.get_by_role('button', name='Log in', exact=True))
                    require(urlsplit(page.url).path.startswith('/user/'), 'login did not reach profile')
                    await goto('/admin/content')
                    passed('anonymous-page-and-browser-login')

                    stage('basic-page-type-and-body')
                    # Drupal 11.4 Standard intentionally ships no content bundles.
                    # Create the Basic page and its formatted body via real forms.
                    await create_type('Basic page', 'page')
                    await goto('/admin/structure/types/manage/page/fields/add-field/text_long/false')
                    await field(page, 'label').fill('Body')
                    await expect(field(page, 'field_name')).to_have_value('body')
                    await submit(page.get_by_role('button', name='Continue', exact=True))
                    # Field settings Save is AJAX-bound. A bare DOM click can no-op before
                    # Drupal.ajax attaches, and expect_navigation then hangs. Wait for the
                    # AJAX binding, strip it, and submit so the browser navigates like a
                    # non-JS form POST (op=Save included).
                    save = page.locator('#edit-submit')
                    await expect(save).to_be_enabled(timeout=120000)
                    await page.wait_for_function(
                        """() => {
                          const btn = document.getElementById('edit-submit');
                          return !!(btn && (btn.getAttribute('data-once') || '').includes('drupal-ajax'));
                        }""",
                        timeout=120000,
                    )
                    await page.evaluate(
                        """() => {
                          const form = document.getElementById('field-config-edit-form');
                          const btn = document.getElementById('edit-submit');
                          btn.removeAttribute('data-once');
                          if (window.Drupal && Drupal.ajax && Drupal.ajax.instances) {
                            Object.keys(Drupal.ajax.instances).forEach((id) => {
                              const instance = Drupal.ajax.instances[id];
                              if (instance && instance.element === btn) {
                                delete Drupal.ajax.instances[id];
                              }
                            });
                          }
                          if (typeof form.requestSubmit === 'function') {
                            form.requestSubmit(btn);
                          } else {
                            btn.click();
                          }
                        }"""
                    )
                    await expect(page).to_have_url(
                        re.compile(r'/admin/structure/types/manage/page/fields(?:$|[?#])'),
                        timeout=600000,
                    )
                    await expect(page.locator('body')).to_contain_text('field_body')
                    passed('basic-page-type-and-body-through-browser')

                    stage('form-validation')
                    await goto('/node/add/page')
                    await fill_body('PHC persisted browser body')
                    # Tamper with the local client constraint checking so the
                    # server must reject the missing title and render its own error.
                    await page.locator('#node-page-form').evaluate('form => form.noValidate = true')
                    await submit(page.get_by_role('button', name='Save', exact=True))
                    await expect(page.locator('body')).to_contain_text('Title field is required.')
                    passed('server-required-field-validation')

                    stage('csrf-rejection')
                    await goto('/node/add/page')
                    await field(page, 'title[0][value]').fill('PHC rejected CSRF page')
                    await fill_body('This body must not be saved')
                    token = field(page, 'form_token')
                    require(await token.count() == 1, 'form CSRF token absent')
                    await token.evaluate("element => element.value = 'invalid'")
                    await submit(page.get_by_role('button', name='Save', exact=True))
                    await expect(page.locator('body')).to_contain_text('The form has become outdated.')
                    await goto('/admin/content')
                    require(await page.locator('td.views-field-title a').count() == 0, 'invalid form created content')
                    passed('csrf-rejection-without-content-side-effect')

                    stage('basic-page-create')
                    await goto('/node/add/page')
                    await field(page, 'title[0][value]').fill('PHC Basic page')
                    await fill_body('PHC persisted browser body')
                    await submit(page.get_by_role('button', name='Save', exact=True))
                    node_path = urlsplit(page.url).path
                    require(bool(re.fullmatch('/node/[0-9]+', node_path)), 'content was not created')
                    await expect(page.locator('body')).to_contain_text('PHC Basic page')
                    await expect(page.locator('body')).to_contain_text('PHC persisted browser body')
                    passed('basic-page-browser-create-and-read')

                    stage('content-type-create')
                    await create_type('PHC acceptance', 'phc_acceptance')
                    passed('content-type-browser-create-and-overview')

                    stage('restart-persistence')
                    old_base = server.base
                    await server.stop()
                    await server.start()
                    require(server.base == old_base, 'restart changed application origin')
                    await goto('/admin/structure/types')
                    await expect(page.locator('body')).to_contain_text('PHC acceptance')
                    await goto(node_path)
                    await expect(page.locator('body')).to_contain_text('PHC persisted browser body')
                    passed('restart-session-content-and-type-persistence')

                    stage('logout-and-anonymous-content')
                    await logout()
                    await goto(node_path)
                    await expect(page.locator('body')).to_contain_text('PHC Basic page')
                    await expect(page.locator('body')).to_contain_text('PHC persisted browser body')
                    response = await context.request.get(server.base + '/admin/structure/types', max_redirects=0)
                    require(response.status == 403, 'logged-out administration request accepted')
                    passed('logout-denial-and-anonymous-persistence', 'browser-and-api')
                    await browser.close()
                except BaseException:
                    fixture.write_private(root / 'browser-network.json', json.dumps(network, indent=2))
                    fixture.write_private(root / 'failure.txt', traceback.format_exc())
                    try:
                        fixture.write_private(root / 'failure.html', await page.content())
                        await page.screenshot(path=str(root / 'failure.png'), timeout=10000)
                    except Exception:
                        pass
                    raise
            await run_until_error(scenario(), failed)
    finally:
        await server.stop()


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--backend', choices=['sqlite', 'pgsql'], default='sqlite')
    parser.add_argument('--reference', action='store_true')
    parser.add_argument('--binary', type=Path)
    parser.add_argument('--supervised-memory-mb', type=int, default=768)
    parser.add_argument('--supervised-workers', type=int, default=2)
    parser.add_argument('--supervised-cgroup', type=Path, help='Enable the PHC worker pilot under this delegated cgroup')
    parser.add_argument('--keep-failed', action='store_true')
    parser.add_argument('--output', type=Path)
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
    lane = 'drupal-' + args.backend
    with common.validation.Evidence(args.evidence_log, lane) as journal:
        journal.group = args.supervised_cgroup or common.validation.process_cgroup(os.getpid())
        return await run(args, journal)


async def run(args, journal):
    task = asyncio.current_task()
    for sig in [signal.SIGINT, signal.SIGTERM]:
        asyncio.get_running_loop().add_signal_handler(sig, task.cancel)
    args.binary = (args.binary or (Path(shutil.which('php') or 'php') if args.reference else REPO / 'target/release/phc')).resolve(strict=True)
    if args.reference:
        require(subprocess.check_output([str(args.binary), '-r', 'echo PHP_MAJOR_VERSION,".",PHP_MINOR_VERSION;']) == b'8.4', 'reference requires PHP 8.4')
    provenance = common.provenance(args.binary)
    provenance['runner_sha256'] = common.sha(Path(__file__))
    provenance['server_helper_sha256'] = common.sha(REPO / 'scripts/accept-wordpress.py')
    provenance['fixture_helper_sha256'] = common.sha(REPO / 'scripts/drupal-fixture.py')
    evidence = {'schema': 1, 'application': 'drupal', 'backend': args.backend,
                'runtime': 'php-reference' if args.reference else 'phc', 'provenance': provenance,
                'checks': [], 'passed': False, 'cleanup_passed': False}
    if args.supervised_cgroup:
        evidence['execution'] = {'backend': 'supervised', 'workers': args.supervised_workers, 'worker_memory_mb': args.supervised_memory_mb}
    root = REPO / 'scratch' / ('drupal-acceptance-' + secrets.token_hex(12))
    root.parent.mkdir(exist_ok=True)
    started = time.monotonic()
    try:
        evidence['stage'] = 'provision'
        journal.mark('provision', fixture_directory=root.name,
                     binary_sha256=evidence['provenance']['binary_sha256'],
                     revision=evidence['provenance']['revision'])
        args_list = [os.sys.executable, str(REPO / 'scripts/drupal-fixture.py'), '--root', str(root), '--backend', args.backend]
        if args.reference:
            args_list.append('--reference')
        process = await asyncio.create_subprocess_exec(*args_list, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        try:
            require(await asyncio.wait_for(process.wait(), 1200) == 0, 'fixture provisioning failed')
        finally:
            if process.returncode is None:
                os.killpg(process.pid, signal.SIGTERM)
                try:
                    await asyncio.wait_for(process.wait(), 10)
                except asyncio.TimeoutError:
                    os.killpg(process.pid, signal.SIGKILL)
                    await process.wait()
        state = fixture.read_state(root)
        evidence['fixture'] = {k: state[k] for k in ['version', 'composer_lock_sha256', 'image', 'pg_trgm'] if k in state}
        if args.evidence_log and state.get('container'):
            pid = subprocess.check_output(
                ['docker', 'inspect', '--format={{.State.Pid}}', state['container']], timeout=5)
            journal.database = common.validation.process_cgroup(int(pid))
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
            if root.exists():
                fixture.remove_owned(fixture.read_state(root))
                if evidence['passed'] or not args.keep_failed:
                    fixture.remove_tree(root)
            evidence['cleanup_passed'] = True
        except Exception as error:
            evidence['passed'] = False
            evidence['cleanup_error_type'] = type(error).__name__
    journal.mark('pass' if evidence['passed'] else 'fail',
                 result_stage=evidence.get('stage'), error_type=evidence.get('error_type'))
    evidence['elapsed_seconds'] = round(time.monotonic() - started, 3)
    encoded = json.dumps(evidence, indent=2) + '\n'
    if args.output:
        common.write_evidence(args.output, encoded)
    print(encoded, end='')
    return 0 if evidence['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(asyncio.run(main()))
