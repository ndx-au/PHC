#!/usr/bin/env python3
"""Acquire pinned stock WordPress and an owned disposable loopback database.

Never installs WordPress or writes application tables. Reference and PHC variants
have different directories, containers, volumes, credentials, salts and ports.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import secrets
import stat
import subprocess
import tempfile
import time
import urllib.request
import zipfile

REPO = Path(__file__).resolve().parent.parent
SPEC = REPO / 'examples/wordpress-standard/fixture.json'
OWNER = 'org.phc.wordpress-fixture'


def command(*args, check=True):
    result = subprocess.run(args, capture_output=True, text=True, timeout=180)
    if check and result.returncode:
        # Docker stderr can echo arguments/configuration. Retain diagnostics only
        # in the owned ignored tree; never print credentials to a public log.
        raise RuntimeError(f'{args[0]} command failed (exit {result.returncode})')
    return result


def download(url, destination, cap):
    with urllib.request.urlopen(url, timeout=60) as response, destination.open('xb') as out:
        size = 0
        while chunk := response.read(1024 * 1024):
            size += len(chunk)
            if size > cap:
                raise ValueError('Official download exceeded fixture cap')
            out.write(chunk)


def extract_verified(archive, destination, checksums):
    with zipfile.ZipFile(archive) as bundle:
        members = bundle.infolist()
        if len(members) > 12000 or sum(m.file_size for m in members) > 256 * 1024 * 1024:
            raise ValueError('Archive expansion exceeds fixture cap')
        for member in members:
            path = PurePosixPath(member.filename)
            if not path.parts or path.parts[0] != 'wordpress' or '..' in path.parts or '\\' in member.filename:
                raise ValueError('Unsafe archive path')
            if stat.S_ISLNK(member.external_attr >> 16):
                raise ValueError('Archive symlinks are forbidden')
            if member.is_dir():
                continue
            relative = Path(*path.parts[1:])
            data = bundle.read(member)
            expected = checksums.get(relative.as_posix())
            if expected is None or hashlib.md5(data, usedforsecurity=False).hexdigest() != expected:
                raise ValueError(f'Official file checksum mismatch: {relative}')
            target = destination / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
        actual = {p.relative_to(destination).as_posix() for p in destination.rglob('*') if p.is_file()}
        if actual != set(checksums):
            raise ValueError('Official checksum file set differs from archive')


def owned_resource(kind, name, token):
    result = command('docker', kind, 'inspect', '--format', '{{json .Labels}}' if kind == 'volume' else '{{json .Config.Labels}}', name, check=False)
    if result.returncode:
        return False
    labels = json.loads(result.stdout) or {}
    if labels.get(OWNER) != token:
        raise ValueError('Refusing to modify a database resource owned by another fixture')
    return True


def remove_owned(state):
    # Validate every resource before deleting any: a mismatched volume must
    # leave the container intact as well.
    resources = []
    for kind, name in [('container', state['container']), ('volume', state['volume'])]:
        if owned_resource(kind, name, state['token']):
            resources.append((kind, name))
    for kind, name in resources:
        command('docker', kind, 'rm', *(['-f'] if kind == 'container' else []), name)


def write_private(path, text):
    with open(path, 'x', opener=lambda p, flags: os.open(p, flags, 0o600)) as stream:
        stream.write(text)


def fixture_root(custom, suffix):
    if custom is None:
        return REPO / 'scratch' / ('wordpress-' + suffix)
    root = custom.absolute()
    scratch = REPO / 'scratch'
    if (root.is_symlink() or scratch.is_symlink() or root.parent != scratch
            or not root.name.startswith('wordpress-acceptance-')):
        raise ValueError('Acceptance root must be a direct scratch/wordpress-acceptance-* child without symlinks')
    return root


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--engine', choices=['mariadb', 'mysql'], default='mariadb')
    parser.add_argument('--reference', action='store_true')
    parser.add_argument('--archive', type=Path, help='Reuse a local archive after validating the pinned SHA-256')
    parser.add_argument('--root', type=Path, help='Independent scratch/wordpress-acceptance-* fixture root')
    parser.add_argument('--listen-port', type=int, help='Explicit free loopback port for an independent fixture')
    changes = parser.add_mutually_exclusive_group()
    changes.add_argument('--reset', action='store_true', help='Remove only owned DB resources and archive the previous owned tree')
    changes.add_argument('--teardown', action='store_true', help='Remove only this fixture\'s labelled container and database volume')
    args = parser.parse_args()
    if args.listen_port is not None and not 1 <= args.listen_port <= 65535:
        parser.error('--listen-port must be between 1 and 65535')
    spec = json.loads(SPEC.read_text())
    suffix = ('reference' if args.reference else 'standard') + ('-mysql' if args.engine == 'mysql' else '')
    root = fixture_root(args.root, suffix)
    marker = root / '.fixture.json'
    if root.is_symlink() or marker.is_symlink() or (root.exists() and not marker.is_file()):
        raise ValueError('Existing path is not an owned WordPress fixture')
    state = json.loads(marker.read_text()) if marker.exists() else None
    if state and (state.get('owner') != OWNER or state.get('engine') != args.engine
                  or state.get('reference') != args.reference):
        raise ValueError('Fixture ownership, engine or runtime differs')
    if args.teardown or args.reset:
        if state:
            remove_owned(state)
            if args.reset:
                backup = root.with_name(root.name + '-saved-' + secrets.token_hex(4))
                root.rename(backup)
                state = None
        if args.teardown:
            print('Owned database resources removed; application tree retained. Use --reset for a fresh fixture.')
            return
    if state:
        if not state.get('complete'):
            raise ValueError('Bootstrap is incomplete; use explicit --reset to archive it and retry')
        if state['archive_sha256'] != spec['archive_sha256']:
            raise ValueError('Existing fixture version differs; choose an explicit reset')
        if not owned_resource('container', state['container'], state['token']):
            raise ValueError('Fixture container is missing; choose explicit --reset')
        command('docker', 'start', state['container'])
        print(f'Reusing {root.relative_to(REPO)}; no application or database state reset')
        return
    if root.parent.is_symlink():
        raise ValueError('Scratch root must not be a symlink')
    root.parent.mkdir(exist_ok=True)
    token = secrets.token_hex(12)
    container = 'phc-wp-' + token
    volume = container + '-data'
    state = {'owner': OWNER, 'token': token, 'container': container, 'volume': volume,
        'engine': args.engine, 'reference': args.reference, 'version': spec['version'],
        'archive_sha256': spec['archive_sha256'], 'theme': spec['default_theme'], 'complete': False}
    with tempfile.TemporaryDirectory(prefix='.wordpress-acquire-', dir=root.parent) as temp:
        staging = Path(temp)
        archive = staging / 'wordpress.zip'
        if args.archive:
            if args.archive.stat().st_size > 64 * 1024 * 1024:
                raise ValueError('Local archive exceeds fixture cap')
            archive.write_bytes(args.archive.read_bytes())
        else:
            download(spec['archive_url'], archive, 64 * 1024 * 1024)
        if hashlib.sha256(archive.read_bytes()).hexdigest() != spec['archive_sha256']:
            raise ValueError('Pinned archive SHA-256 differs')
        sums = staging / 'checksums.json'
        download(spec['checksums_url'], sums, 4 * 1024 * 1024)
        checksums = json.loads(sums.read_text())['checksums']
        public = staging / 'public'
        public.mkdir()
        extract_verified(archive, public, checksums)
        if not (public / 'wp-content/themes' / spec['default_theme'] / 'style.css').is_file():
            raise ValueError('Pinned default theme is absent')
        root.mkdir(mode=0o700)
        write_private(marker, json.dumps(state, indent=2) + '\n')
        public.rename(root / 'public')
    image = spec[args.engine + '_image']
    if command('docker', 'image', 'inspect', image, check=False).returncode:
        command('docker', 'pull', image)
    details = json.loads(command('docker', 'image', 'inspect', image).stdout)[0]
    digest = next(iter(details.get('RepoDigests') or []), None)
    if not digest:
        raise ValueError('Database image has no immutable repository digest')
    state['image'] = digest
    marker.write_text(json.dumps(state, indent=2) + '\n')
    password = secrets.token_hex(24)
    env = root / 'database.env'
    write_private(env, f'MYSQL_DATABASE=phc_fixture\nMYSQL_USER=phc_fixture\nMYSQL_PASSWORD={password}\nMYSQL_ROOT_PASSWORD={secrets.token_hex(24)}\n')
    command('docker', 'volume', 'create', '--label', OWNER + '=' + token, volume)
    command('docker', 'run', '-d', '--name', container, '--label', OWNER + '=' + token,
        '--memory', '768m', '--memory-swap', '768m', '--cpus', '2', '--pids-limit', '256', '--env-file', str(env),
        '-p', '127.0.0.1::3306', '-v', volume + ':/var/lib/mysql', digest)
    for _ in range(120):
        ready = command('docker', 'exec', container, 'sh', '-c',
            'MYSQL_PWD="$MYSQL_PASSWORD" ' + ('mariadb' if args.engine == 'mariadb' else 'mysql') + ' -h 127.0.0.1 -u "$MYSQL_USER" "$MYSQL_DATABASE" -e "SELECT 1"', check=False)
        if ready.returncode == 0:
            break
        time.sleep(0.5)
    else:
        raise RuntimeError('Owned database did not become ready; teardown/reset via the ownership marker')
    port = command('docker', 'port', container, '3306/tcp').stdout.strip().rsplit(':', 1)[1]
    state['database_port'] = int(port)
    marker.write_text(json.dumps(state, indent=2) + '\n')
    lines = ["<?php", "// Generated private disposable-fixture configuration.",
        "define('DB_NAME','phc_fixture');", "define('DB_USER','phc_fixture');",
        f"define('DB_PASSWORD','{password}');", f"define('DB_HOST','127.0.0.1:{port}');",
        "define('DB_CHARSET','utf8mb4');", "define('DB_COLLATE','');"]
    for key in ['AUTH_KEY','SECURE_AUTH_KEY','LOGGED_IN_KEY','NONCE_KEY','AUTH_SALT','SECURE_AUTH_SALT','LOGGED_IN_SALT','NONCE_SALT']:
        lines.append(f"define('{key}','{secrets.token_hex(48)}');")
    lines += ["$table_prefix='wp_';", "define('WP_ENVIRONMENT_TYPE','local');",
        "define('DISABLE_WP_CRON',true);", "define('AUTOMATIC_UPDATER_DISABLED',true);",
        "define('WP_HTTP_BLOCK_EXTERNAL',true);", "if(!defined('ABSPATH')) define('ABSPATH',__DIR__.'/');",
        "require_once ABSPATH.'wp-settings.php';", '']
    write_private(root / 'public/wp-config.php', '\n'.join(lines))
    config = (REPO / 'examples/wordpress-standard/phc.toml').read_text()
    port = args.listen_port or 8093 + int(args.reference) + (2 if args.engine == 'mysql' else 0)
    (root / 'phc.toml').write_text(config.replace('127.0.0.1:8093', f'127.0.0.1:{port}'))
    state['complete'] = True
    marker.write_text(json.dumps(state, indent=2) + '\n')
    print(f'Pinned WordPress {spec["version"]}, theme {spec["default_theme"]}; owned {args.engine} fixture at {root.relative_to(REPO)}')
    print('Application tables have not been installed. Start the chosen PHP runtime and use the real web installer.')


if __name__ == '__main__':
    try:
        main()
    except (ValueError, RuntimeError, OSError, KeyError, subprocess.TimeoutExpired) as error:
        raise SystemExit(str(error))
