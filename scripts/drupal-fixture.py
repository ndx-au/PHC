#!/usr/bin/env python3
"""Provision a fresh pinned Drupal tree and an owned optional PostgreSQL service.

No application tables or installer state are created. The stock web installer
must create the database configuration and site. Retained fixtures are forbidden.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import stat
import subprocess
import tempfile
import time

REPO = Path(__file__).resolve().parent.parent
TEMPLATE = REPO / 'examples/drupal-standard'
OWNER = 'org.phc.drupal-fixture'


def command(*args, check=True):
    result = subprocess.run(args, capture_output=True, text=True, timeout=900)
    if check and result.returncode:
        raise RuntimeError(f'{args[0]} command failed (exit {result.returncode})')
    return result


def write_private(path, text):
    with open(path, 'x', opener=lambda p, flags: os.open(p, flags, 0o600)) as stream:
        stream.write(text)


def save_state(root, state):
    with tempfile.NamedTemporaryFile(mode='w', dir=root, delete=False) as temp:
        json.dump(state, temp, indent=2)
        temp.write('\n')
    os.replace(temp.name, root / '.fixture.json')


def fixture_root(path):
    root = path.absolute()
    scratch = REPO / 'scratch'
    if (root.is_symlink() or scratch.is_symlink() or root.parent != scratch
            or not root.name.startswith('drupal-acceptance-')):
        raise ValueError('Drupal acceptance root must be a direct scratch/drupal-acceptance-* child without symlinks')
    return root


def read_state(root):
    root = fixture_root(root)
    marker = root / '.fixture.json'
    if not marker.is_file() or marker.is_symlink():
        raise ValueError('Fixture ownership marker missing or invalid')
    state = json.loads(marker.read_text())
    if state.get('owner') != OWNER:
        raise ValueError('Fixture ownership differs')
    return state


def remove_owned(state):
    if state['backend'] != 'pgsql':
        return
    result = command('docker', 'container', 'inspect', '--format', '{{json .Config.Labels}}', state['container'], check=False)
    if result.returncode:
        return
    if (json.loads(result.stdout) or {}).get(OWNER) != state['token']:
        raise ValueError('Refusing to remove a database owned by another fixture')
    command('docker', 'container', 'rm', '-f', state['container'])


def remove_tree(root):
    # Drupal hardens sites/default to read-only after installation. Restore
    # owner access only inside a validated owned root; never follow symlinks.
    read_state(root)
    for directory, _, _ in os.walk(root, followlinks=False):
        path = Path(directory)
        if not path.is_symlink():
            path.chmod(stat.S_IMODE(path.stat().st_mode) | stat.S_IRWXU)
    shutil.rmtree(root)


def wait_for_postgres(container):
    # The entrypoint starts a socket-only server while creating the database.
    # Only the final server listens on TCP and survives initialization.
    for _ in range(120):
        ready = command('docker', 'exec', container, 'pg_isready', '-h', '127.0.0.1',
                        '-U', 'phc_fixture', '-d', 'phc_fixture', check=False)
        if ready.returncode == 0:
            return
        time.sleep(0.5)
    raise RuntimeError('Owned PostgreSQL did not become ready')


def provision(root, backend, reference):
    root = fixture_root(root)
    if root.exists():
        raise ValueError('Acceptance fixtures must be fresh; refusing an existing tree')
    spec = json.loads((TEMPLATE / 'fixture.json').read_text())
    for name in ['composer.json', 'composer.lock']:
        expected = spec[name.replace('.', '_') + '_sha256']
        if hashlib.sha256((TEMPLATE / name).read_bytes()).hexdigest() != expected:
            raise ValueError('Pinned Composer metadata differs from fixture manifest')
    root.parent.mkdir(exist_ok=True)
    root.mkdir(mode=0o700)
    token = secrets.token_hex(12)
    state = {'owner': OWNER, 'token': token, 'backend': backend, 'reference': reference,
             'version': spec['version'], 'complete': False,
             'composer_lock_sha256': spec['composer_lock_sha256']}
    if backend == 'pgsql':
        state['container'] = 'phc-drupal-' + token
    save_state(root, state)
    for name in ['composer.json', 'composer.lock']:
        shutil.copyfile(TEMPLATE / name, root / name)
    with (root / 'composer.log').open('w') as log:
        result = subprocess.run(['composer', 'install', '--no-dev', '--prefer-dist', '--no-interaction', '--no-progress'],
                                cwd=root, stdout=log, stderr=log, timeout=900)
    if result.returncode:
        raise RuntimeError('Pinned Composer install failed; inspect private composer.log')
    if hashlib.sha256((root / 'composer.lock').read_bytes()).hexdigest() != spec['composer_lock_sha256']:
        raise ValueError('Composer changed the pinned lock')
    public = root / 'web'
    settings = public / 'sites/default/settings.php'
    shutil.copyfile(public / 'sites/default/default.settings.php', settings)
    settings.chmod(0o600)
    (public / 'sites/default/files').mkdir(mode=0o700, exist_ok=True)
    # Core registers the Twig filesystem loader with '.' so non-namespaced
    # template names stay relative. Under PHP's built-in server that cwd-relative
    # resolution 500s after process recycle; pin the loader to the app root.
    services = public / 'sites/default/services.phc.yml'
    write_private(
        services,
        "services:\n"
        "  twig.loader.filesystem:\n"
        "    class: Drupal\\Core\\Template\\Loader\\FilesystemLoader\n"
        "    arguments: ['%app.root%', '@module_handler', '@theme_handler', '%twig.config%']\n"
        "    tags:\n"
        "      - { name: twig.loader, priority: 100 }\n",
    )
    with settings.open('a') as stream:
        stream.write("\n$settings['trusted_host_patterns'] = ['^127\\\\.0\\\\.0\\\\.1$'];\n")
        stream.write(
            "$settings['container_yamls'][] = $app_root . '/sites/default/services.phc.yml';\n"
        )
        # Skip aggregate rebuilds during browser acceptance; each aggregate is a
        # PHP request that contends with install/batch/form workers.
        stream.write("$config['system.performance']['css']['preprocess'] = FALSE;\n")
        stream.write("$config['system.performance']['js']['preprocess'] = FALSE;\n")
    config = (TEMPLATE / 'phc.toml').read_text().replace('127.0.0.1:8088', '127.0.0.1:0')
    config = config.replace('request_memory_mb = 256', 'request_memory_mb = 512').replace('"256M"', '"512M"')
    config = config.replace('env_allowlist = ["HOME", "PATH", "LANG"]', 'env_allowlist = []')
    config = config.replace('display_errors = "1"', 'display_errors = "0"')
    # Fresh install batch progress issues concurrent asset/batch requests.
    config = config.replace('workers = 2', 'workers = 8')
    if 'workers = 4' in config:
        config = config.replace('workers = 4', 'workers = 8')
    # Browser asset loading needs more than the two reservations admitted by
    # the generic 32-MiB body / 64-MiB buffer defaults. Keep bounded admission
    # and size the trusted fixture for its small forms and parallel CSS/JS.
    config = config.replace('[runtime]', 'max_body_mb = 4\nmax_upload_mb = 4\nmax_static_mb = 8\nbuffer_budget_mb = 128\n\n[runtime]')
    if backend == 'pgsql':
        config = config.replace('allow_network = false', 'allow_network = true')
    (root / 'phc.toml').write_text(config)
    if backend == 'pgsql':
        image = spec['postgres_image']
        if command('docker', 'image', 'inspect', image, check=False).returncode:
            command('docker', 'pull', image)
        image_info = json.loads(command('docker', 'image', 'inspect', image).stdout)[0]
        digest = next(iter(image_info.get('RepoDigests') or []), None)
        if not digest:
            raise ValueError('PostgreSQL image has no immutable repository digest')
        state['image'] = digest
        save_state(root, state)
        password = secrets.token_hex(24)
        write_private(root / 'database.env', f'POSTGRES_DB=phc_fixture\nPOSTGRES_USER=phc_fixture\nPOSTGRES_PASSWORD={password}\n')
        command('docker', 'run', '-d', '--name', state['container'], '--label', OWNER + '=' + token,
                '--memory', '768m', '--memory-swap', '768m', '--cpus', '2', '--pids-limit', '256', '--env-file', str(root / 'database.env'),
                '--tmpfs', '/var/lib/postgresql/data', '-p', '127.0.0.1::5432', digest)
        wait_for_postgres(state['container'])
        command('docker', 'exec', state['container'], 'psql', '-U', 'phc_fixture', '-d', 'phc_fixture',
                '-v', 'ON_ERROR_STOP=1', '-c', 'CREATE EXTENSION pg_trgm')
        port = int(command('docker', 'port', state['container'], '5432/tcp').stdout.strip().rsplit(':', 1)[1])
        write_private(root / 'database.json', json.dumps({'database': 'phc_fixture', 'username': 'phc_fixture',
                                                       'password': password, 'host': '127.0.0.1', 'port': port}))
        state['pg_trgm'] = command('docker', 'exec', state['container'], 'psql', '-U', 'phc_fixture', '-d', 'phc_fixture',
                                   '-Atc', "SELECT extversion FROM pg_extension WHERE extname='pg_trgm'").stdout.strip()
    state['complete'] = True
    save_state(root, state)
    print('Fresh pinned Drupal fixture provisioned; application tables have not been installed')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, required=True)
    parser.add_argument('--backend', choices=['sqlite', 'pgsql'], default='sqlite')
    parser.add_argument('--reference', action='store_true')
    parser.add_argument('--teardown', action='store_true')
    args = parser.parse_args()
    root = fixture_root(args.root)
    if args.teardown:
        state = read_state(root)
        if state['backend'] != args.backend or state['reference'] != args.reference:
            raise ValueError('Fixture backend/runtime differs')
        remove_owned(state)
    else:
        provision(root, args.backend, args.reference)


if __name__ == '__main__':
    try:
        main()
    except (ValueError, RuntimeError, OSError, KeyError, subprocess.TimeoutExpired) as error:
        raise SystemExit(str(error))
