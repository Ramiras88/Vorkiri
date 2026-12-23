"""Offline snapshots for the dedicated closed Compose lab. No arbitrary paths or targets."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess as sp
import sys

ROOT = Path('/opt/vorkiri-lite-lab')
SOURCE = 'vklite27'
RESTORE = 'vkrecover28'
SNAP = ROOT/'snapshot'


def require(condition, cause):
    if not condition:
        raise ValueError(cause)


def regular(path):
    status = path.lstat()
    require(stat.S_ISREG(status.st_mode) and status.st_nlink == 1, 'not a private file')


def directory(path):
    require(stat.S_ISDIR(path.lstat().st_mode), 'not a real directory')


def blobs(base):
    directory(base)
    for sub in sorted(base.iterdir()):
        require(re.fullmatch('[a-f0-9]{2}', sub.name), 'unexpected attachment prefix')
        directory(sub)
        for path in sorted(sub.iterdir()):
            require(re.fullmatch(sub.name + '[a-f0-9]{30}', path.name), 'unexpected attachment name')
            regular(path)
            yield path


def fingerprint(path):
    regular(path)
    with path.open('rb') as f:
        return [path.stat().st_size, hashlib.file_digest(f, 'sha256').hexdigest()]


def inventory(folder):
    directory(folder)
    dump = folder/'db.dump'
    regular(dump)
    with dump.open('rb') as f:
        require(f.read(5) == b'PGDMP', 'not a PostgreSQL custom dump')
    files = {f.name: fingerprint(f) for f in blobs(folder/'files')}
    return {'version': 1, 'database': fingerprint(dump), 'files': files}


def seal(folder):
    info = inventory(folder)
    with (folder/'manifest.json').open('x') as out:
        json.dump(info, out, sort_keys=True)
        out.flush()
        os.fsync(out.fileno())


def verify(folder):
    directory(folder)
    require({p.name for p in folder.iterdir()} == {'db.dump', 'manifest.json', 'files'}, 'snapshot incomplete')
    meta = folder/'manifest.json'
    regular(meta)
    expected = json.loads(meta.read_text())
    require(inventory(folder) == expected, 'snapshot mismatch')
    return expected


def docker(*args, stdin=None, stdout=sp.PIPE):
    result = sp.run(['docker', *args], stdin=stdin if stdin else sp.DEVNULL, stdout=stdout,
                    stderr=sp.PIPE, timeout=100, env={'PATH': '/usr/bin:/bin', 'DOCKER_HOST': 'unix:///run/docker.sock'})
    require(result.returncode == 0, 'Docker operation failed: '+args[0]+' '+args[1])
    return (result.stdout or b'').decode().strip()


def compose(name, *args, **kw):
    require(name in (SOURCE, RESTORE), 'incorrect project')
    return docker('compose', '-f', 'compose.yaml', '-p', name, *args, **kw)


def files(name):
    result = {}
    for vol in ('db', 'files'):
        ident = name+'_'+vol
        v = json.loads(docker('volume', 'inspect', ident))[0]
        require(v['Driver'] == 'local' and not v.get('Options') and v['Scope'] == 'local'
                and v['Labels']['com.docker.compose.project'] == name
                and v['Labels']['com.docker.compose.volume'] == vol, 'unowned volume')
        path = Path(v['Mountpoint'])
        require(path == Path('/var/lib/docker/volumes')/ident/'_data' and path.resolve() == path, 'volume path mismatch')
        directory(path)
        result[vol] = path
    return result['files']


def identities(name):
    ids = compose(name, 'ps', '-aq').splitlines()
    require(len(ids) == 4, 'expected four services')
    found = {}
    for item in json.loads(docker('inspect', *ids)):
        labels = item['Config']['Labels']
        service = labels['com.docker.compose.service']
        require(labels['com.docker.compose.project'] == name and not item['HostConfig']['PortBindings'], 'foreign or exposed service')
        if service in ('pg', 'api'):
            expected = ('db', '/var/lib/postgresql') if service == 'pg' else ('files', '/data/files')
            require(any(m['Destination'] == expected[1] and m.get('Name') == name+'_'+expected[0]
                        for m in item['Mounts']), 'wrong data mount')
        found[service] = item['Id']
    require(set(found) == {'pg', 'api', 'edge', 'rtc'}, 'wrong services')
    return found


def record(event):
    with (ROOT/'recovery.log').open('a') as out:
        print(event, file=out, flush=True)
        os.fsync(out.fileno())
    print(event, flush=True)


def copy_files(src, dst, restore=False):
    require(not any(dst.iterdir()), 'refusing nonempty destination')
    if restore:
        os.chown(dst, 10001, 10001)
    for path in blobs(src):
        sub = dst/path.parent.name
        if not sub.exists():
            sub.mkdir(mode=0o700)
            if restore:
                os.chown(sub, 10001, 10001)
        target = sub/path.name
        with path.open('rb') as inp, target.open('xb') as out:
            shutil.copyfileobj(inp, out, 1024*1024)
            out.flush()
            os.fsync(out.fileno())
        if restore:
            os.chown(target, 10001, 10001)
        require(fingerprint(path) == fingerprint(target), 'bad attachment copy')


def dbfiles(name):
    result = compose(name, 'exec', '-T', 'pg', 'psql', '-XAt', '-v', 'ON_ERROR_STOP=1', '-U', 'vkowner', '-d', 'vkdb',
                     '-c', "SELECT replace(id::text,'-',''),size FROM files ORDER BY id")
    return {k: int(v) for k, v in (row.split('|') for row in result.splitlines())}


def match_db(name, info):
    objects = info['files']
    rows = dbfiles(name)
    require(all(key in objects and objects[key][0] == size for key, size in rows.items()), 'missing attachment data')


def backup():
    before = identities(SOURCE)
    src = files(SOURCE)
    tmp = ROOT/'snapshot.partial'
    require(not SNAP.exists() and not tmp.exists(), 'existing backup')
    require(set(compose(SOURCE, 'ps', '--services', '--status', 'running').split()) == set(before), 'not a running source')
    tmp.mkdir(mode=0o700)
    (tmp/'files').mkdir()
    record('PAUSE_WRITES')
    try:
        compose(SOURCE, 'stop', 'edge', 'api')
        require(set(compose(SOURCE, 'ps', '--services', '--status', 'running').split()) == {'pg', 'rtc'}, 'writers still active')
        with (tmp/'db.dump').open('xb') as out:
            compose(SOURCE, 'exec', '-T', 'pg', 'pg_dump', '-Fc', '--no-owner', '--no-privileges', '-U', 'vkapp', '-d', 'vkdb', stdout=out)
            out.flush()
            os.fsync(out.fileno())
        copy_files(src, tmp/'files')
        seal(tmp)
        match_db(SOURCE, verify(tmp))
        with (tmp/'db.dump').open('rb') as data:
            compose(SOURCE, 'exec', '-T', 'pg', 'pg_restore', '--list', stdin=data)
        require(not SNAP.exists(), 'refusing to overwrite')
        tmp.rename(SNAP)
        record('SNAPSHOT_VERIFIED')
    finally:
        require(identities(SOURCE) == before, 'unexpected container replacement')
        compose(SOURCE, 'start', 'api', 'edge')
        record('SOURCE_RESTARTED')


def restore():
    info = verify(SNAP)
    src = files(SOURCE)
    require(not docker('ps', '-aq'), 'detach original project first, preserving both volumes')
    require(set(docker('volume', 'ls', '-q').split()) == {SOURCE+'_db', SOURCE+'_files'}, 'destination must be absent')
    require(not docker('network', 'ls', '-q', '--filter', 'name='+RESTORE), 'network already exists')
    record('CREATE_NEW_DESTINATION')
    compose(RESTORE, 'up', '--no-start')
    identities(RESTORE)
    dest = files(RESTORE)
    require(not src.samefile(dest), 'source and destination overlap')
    copy_files(SNAP/'files', dest, restore=True)
    compose(RESTORE, 'up', '-d', '--wait', '--wait-timeout', '60', 'pg')
    child = sp.run([sys.executable, '-IB', 'prepare.py', 'initdb'], env={'COMPOSE_PROJECT_NAME': RESTORE,
                    'PATH': '/usr/bin:/bin', 'DOCKER_HOST': 'unix:///run/docker.sock'}, capture_output=True, timeout=40)
    require(child.returncode == 0, 'new database initialization failed')
    with (SNAP/'db.dump').open('rb') as data:
        compose(RESTORE, 'exec', '-T', 'pg', 'pg_restore', '--single-transaction', '--exit-on-error',
                '--no-owner', '--no-privileges', '-U', 'vkapp', '-d', 'vkdb', stdin=data)
    match_db(RESTORE, info)
    require({f.name: fingerprint(f) for f in blobs(dest)} == info['files'], 'restore mismatch')
    record('DB_AND_BLOBS_MATCH')
    compose(RESTORE, 'up', '-d', '--wait', '--wait-timeout', '60')
    identities(RESTORE)
    record('RESTORED_NEEDS_CLIENT_CHECK')


if __name__ == '__main__':
    os.umask(0o077)
    require(os.getuid() == 0 and Path.cwd() == ROOT and ROOT.resolve() == ROOT and ROOT.stat().st_mode & 0o077 == 0, 'incorrect lab')
    try:
        {'backup': backup, 'verify': lambda: verify(SNAP), 'restore': restore}[sys.argv[1]]()
    except (ValueError, KeyError, OSError, sp.SubprocessError) as error:
        print('STOP', type(error).__name__, getattr(error.__traceback__.tb_next, 'tb_lineno', 0))
        raise SystemExit(1) from None
