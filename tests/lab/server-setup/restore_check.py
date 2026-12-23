"""Disposable, idle lab only. Verify a fresh local backup against a separate restore.

Run from /opt/vorkiri with python3 -IB. Never replace or stop source services.
The VM must contain only synthetic fixtures, including a message and a file.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess as sp
import sys
import time

ROOT = Path('/opt/vorkiri')
LABEL = 'io.vorkiri.restore-check'
TABLES = ('users', 'devices', 'guilds', 'guild_members', 'roles', 'member_roles',
          'channels', 'messages', 'files', 'invites')


def require(ok):
    if not ok:
        raise ValueError('lab check failed')


def docker(*args, stream=None):
    return sp.run(['/usr/bin/docker', '-H', 'unix:///run/docker.sock', *args],
                  stdin=stream if stream is not None else sp.DEVNULL,
                  env={'PATH': '/usr/bin:/bin'}, capture_output=True,
                  timeout=180, check=True).stdout.strip()


def fingerprint(container):
    # Compare every column without writing account or message data to logs.
    result = {}
    for table in TABLES:
        query = (f"SELECT row_to_json(t)::text AS row_data FROM public.{table} AS t "
                 'ORDER BY row_to_json(t)::text COLLATE "C"')
        rows = docker('exec', container, 'psql', '-XAtq', '-U', 'vkapp', '-d', 'vkdb', '-c', query)
        result[table] = len(rows.splitlines()), hashlib.sha256(rows).digest()
    require(all(result[name][0] > 0 for name in ('users', 'channels', 'messages', 'files')))
    return result


def cleanup(backup, key, container, dest, volumes):
    # Creation can succeed even when the CLI times out before returning an ID.
    selector = 'label=' + LABEL + '=' + key
    scans = {'container': ('ps', '-aq', '--no-trunc', '--filter', selector),
             'volume': ('volume', 'ls', '-q', '--filter', selector)}
    failed = False
    for kind, command in scans.items():
        known = volumes if kind == 'volume' else ([dest] if dest else [])
        try:
            listed = docker(*command).decode().split()
        except Exception:
            failed = True
            listed = []
        for ident in dict.fromkeys(known + listed):
            try:
                if kind == 'container':
                    require(container and re.fullmatch('[a-f0-9]{64}', ident))
                    require(dest is None or ident == dest)
                    record = backup.inspect(kind, ident)
                    require(record['Id'] == ident and record['Name'] == '/' + container)
                    require(record['Labels'].get(LABEL) == key)
                    docker('container', 'rm', '-f', ident)
                else:
                    require(ident in volumes)
                    record = backup.inspect(kind, ident)
                    require(record['Name'] == ident and record['Labels'].get(LABEL) == key)
                    docker('volume', 'rm', ident)
            except Exception:
                failed = True
    for command in scans.values():
        try:
            require(not docker(*command))
        except Exception:
            failed = True
    require(not failed)


def drill(backup, *, probe=None, network='none'):
    # The optional lab API supplies its own private, checked network ID.
    require((probe is None and network == 'none') or
            (callable(probe) and re.fullmatch('[a-f0-9]{64}', network)))
    install = backup.identity()
    require((ROOT / 'committed').read_text().strip() == install)
    pg, files = backup.source(install)
    store = ROOT / 'backups'
    backup.private(store, True)
    snapshot = max(p for p in store.iterdir() if re.fullmatch(install + r'-[0-9]{8}T[0-9]{12}Z', p.name))
    backup.verify(snapshot, snapshot.name, install, pg)
    manifest = json.loads((snapshot / 'manifest.json').read_bytes())
    before = fingerprint(pg)
    require(before['files'][0] == len(manifest['files']))
    image = docker('inspect', '--format', '{{.Image}}', pg).decode()
    require(re.fullmatch('sha256:[0-9a-f]{64}', image))
    key = secrets.token_hex(16)
    label = LABEL + '=' + key
    db, blobs = ('vk-check-' + key + suffix for suffix in ('-db', '-files'))
    volumes = []
    container = None
    dest = None
    try:
        taken = docker('volume', 'ls', '-q').decode().split()
        for name in (db, blobs):
            require(name not in taken)
            volumes.append(name)
            require(docker('volume', 'create', '--label', label, name).decode() == name)
            record = backup.inspect('volume', name)
            require(record['Name'] == name and record['Labels'].get(LABEL) == key
                    and record['Driver'] == 'local' and not record['Options'])
            path = backup.VOLUMES / name / '_data'
            require(str(path) == record['Mountpoint'] and path.resolve(strict=True) == path and not any(path.iterdir()))
        require(not path.samefile(files))
        copied = 0
        for name, expected in manifest['files'].items():
            rel = Path(name[:2]) / name
            require(backup.fingerprint(snapshot / 'files' / rel, backup.MAX_BYTES) == expected)
            target = path / rel
            target.parent.mkdir(exist_ok=True, mode=0o700)
            with (snapshot / 'files' / rel).open('rb') as src, target.open('xb') as dst:
                shutil.copyfileobj(src, dst)
            require(backup.fingerprint(target, backup.MAX_BYTES) == expected)
            with backup.blob(files, name, expected[0]) as live:
                require(hashlib.file_digest(live, 'sha256').hexdigest() == expected[1])
            copied += expected[0]
        # No port or shared network; no source mount, role password or working server settings.
        require(not docker('ps', '-aq', '--no-trunc', '--filter', 'label=' + label))
        container = 'vk-check-' + key + '-pg'
        resp = docker('run', '-d', '--pull', 'never', '--network', network, '--label', label,
                      '--name', container,
                      '--memory', '320m', '--memory-swap', '320m', '--pids-limit', '96',
                      '--security-opt', 'no-new-privileges', '-v', db + ':/var/lib/postgresql',
                      '-e', 'POSTGRES_DB=maintenance',
                      '--entrypoint', 'sh', image, '-ec',
                      'export POSTGRES_PASSWORD=$(head -c 36 /dev/urandom | base64); '
                      'exec docker-entrypoint.sh postgres -c listen_addresses=' + ('127.0.0.1' if probe else '')).decode()
        require(re.fullmatch('[a-f0-9]{64}', resp))
        dest = resp
        for _ in range(60):
            if docker('exec', dest, 'cat', '/proc/1/comm') == b'postgres':
                try:
                    docker('exec', dest, 'pg_isready', '-U', 'postgres', '-d', 'maintenance')
                    break
                except sp.CalledProcessError:
                    pass
            time.sleep(1)
        else:
            raise TimeoutError
        docker('exec', dest, 'createuser', '-U', 'postgres', '--no-superuser', 'vkapp')
        docker('exec', dest, 'createdb', '-U', 'postgres', '-O', 'vkapp', 'vkdb')
        with (snapshot / 'db.dump').open('rb', buffering=0) as dump:
            docker('exec', '-i', dest, 'pg_restore', '--single-transaction', '--exit-on-error',
                   '--no-owner', '--no-privileges', '-U', 'vkapp', '-d', 'vkdb', stream=dump)
        require(before == fingerprint(dest) == fingerprint(pg))
        if probe:
            probe(dest, blobs, path)
            require(before == fingerprint(pg))
        require(backup.source(install) == (pg, files))
        return len(before), before['messages'][0], before['files'][0], copied
    finally:
        cleanup(backup, key, container, dest, volumes)


if __name__ == '__main__':
    try:
        require(sys.argv[1:] == ['--disposable-lab'] and sys.flags.isolated and os.geteuid() == 0)
        require(Path.cwd() == ROOT and ROOT.resolve(strict=True) == ROOT)
        for path in (ROOT, ROOT / 'backup.py'):
            require(path.lstat().st_uid == 0 and not path.is_symlink() and not path.stat().st_mode & 0o022)
        sys.path.insert(0, str(ROOT))
        import backup
        with backup.guard():
            counts = drill(backup)
        print('RESTORE_CLEAN_OK tables=%d messages=%d files=%d bytes=%d' % counts)
    except Exception as exc:
        trace = exc.__traceback__
        while (trace.tb_next and trace.tb_next.tb_frame.f_code.co_filename == __file__
               and trace.tb_next.tb_frame.f_code.co_name != 'require'):
            trace = trace.tb_next
        print('CHECK_FAILED', type(exc).__name__, trace.tb_lineno)
        sys.exit(1)