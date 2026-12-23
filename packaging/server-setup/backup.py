"""Local Vorkiri snapshots. Run as root in /opt/vorkiri, with python3 -IB.

Use the files table *from the custom dump*, not a second live SELECT. The
server publishes immutable UUID objects before committing their rows. A
concurrent removal before open aborts this run rather than publishing a gap.
No database restore, stack changes, Compose interpolation or key files.
"""
import argparse
from contextlib import contextmanager
from datetime import datetime, timezone
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import signal
import stat
import subprocess as sp
import sys
import tempfile

ROOT = Path('/opt/vorkiri')
VOLUMES = Path('/var/lib/docker/volumes')
DOCKER = '/usr/bin/docker'
ENV = {'PATH': '/usr/bin:/bin', 'DOCKER_HOST': 'unix:///run/docker.sock'}
LABEL = 'io.vorkiri.install'

KEEP = 7
MAX_FILES = 100_000
MAX_SQL = 32 * 1024**2
MAX_BYTES = 8 * 1024**3
RESERVE = 1024**3


def require(ok):
    if not ok:
        raise ValueError('backup check failed')


def private(path, directory=False):
    st = path.lstat()
    require(stat.S_ISDIR(st.st_mode) if directory else stat.S_ISREG(st.st_mode) and st.st_nlink == 1)
    if os.name == 'posix':
        require(st.st_uid == os.geteuid() and stat.S_IMODE(st.st_mode) == (0o700 if directory else 0o600))
    return st.st_size


def identity():
    path = ROOT / 'install.id'
    require(private(path) <= 33)
    raw = path.read_bytes()
    require(re.fullmatch(rb'[a-f0-9]{32}\n?', raw))
    return raw[:32].decode('ascii')


def inspect(kind, name):
    # Never request Config.Env or the container launch command.
    fields = (['Name', 'Driver', 'Scope', 'Options', 'Mountpoint', 'Labels'] if kind == 'volume'
              else ['Name', 'Id', 'State.Running', 'Config.Labels', 'Mounts'])
    fmt = '[' + ','.join('{{json .' + field + '}}' for field in fields) + ']'
    raw = sp.run([DOCKER, kind, 'inspect', '--format', fmt, name], check=True, timeout=30,
                 stdin=sp.DEVNULL, stdout=sp.PIPE, stderr=sp.DEVNULL, env=ENV).stdout
    return {f.split('.')[-1]: v for f, v in zip(fields, json.loads(raw), strict=True)}


def volume_names(install):
    require(re.fullmatch('[a-f0-9]{32}', install))
    path = ROOT / '.env'
    require(private(path) <= 64 * 1024)
    names = {}
    for line in path.read_text(encoding='utf8').split('\n'):
        # Count noncanonical assignments too, so a second spelling cannot override the selection.
        if not re.match(r'\s*(?:export\s+)?VK_(DB|FILES)_VOLUME\b', line):
            continue
        match = re.fullmatch(r'VK_(DB|FILES)_VOLUME="([^"]*)"', line)
        require(match and match[1] not in names)
        names[match[1]] = match[2]
    require(names.keys() == {'DB', 'FILES'})
    db, files = names['DB'], names['FILES']
    require(re.fullmatch(r'vorkiri_db(?:_[a-f0-9]{32})?', db)
            and files == 'vorkiri_files' + db.removeprefix('vorkiri_db'))
    return db, files


def source(install):
    db, files = volume_names(install)
    generation = db.partition('vorkiri_db_')[2]
    for name, svc, dest in [(db, 'pg', '/var/lib/postgresql'), (files, 'api', '/data/files')]:
        v = inspect('volume', name)
        path = VOLUMES / name / '_data'
        labels = v.get('Labels') or {}
        require(v['Name'] == name and v['Driver'] == v['Scope'] == 'local' and not v['Options']
                and labels.get(LABEL) == install and v['Mountpoint'] == str(path)
                and (not generation or labels.get('io.vorkiri.generation') == generation)
                and path.resolve(strict=True) == path and path.is_dir())
        container = 'vorkiri-' + svc + '-1'
        c = inspect('container', container)
        labels = c.get('Labels') or {}
        require(c['Name'] == '/' + container and labels.get(LABEL) == install
                and labels.get('com.docker.compose.project') == 'vorkiri'
                and labels.get('com.docker.compose.service') == svc)
        mounts = [m for m in c['Mounts'] if m['Destination'] == dest or m['Destination'].startswith(dest + '/')]
        require(len(mounts) == 1 and mounts[0]['Type'] == 'volume' and mounts[0]['Name'] == name
                and mounts[0]['Source'] == str(path) and mounts[0]['Destination'] == dest)
        if svc == 'pg':
            pg = c['Id']
            require(c['Running'] is True and re.fullmatch('[a-f0-9]{64}', pg))
    return pg, path


def rows(sql):
    """Read pg_restore --data-only -n public -t files, never execute its SQL."""
    result = {}
    columns = None
    done = False
    for line in sql.split(b'\n'):
        if line.startswith(b'COPY '):
            require(columns is None)
            header = re.fullmatch(rb'COPY public\.files \(([a-z_, 0-9]+)\) FROM stdin;', line)
            require(header)
            columns = header[1].split(b', ')
            require(len(columns) == len(set(columns)))
            key, size = columns.index(b'id'), columns.index(b'size')
        elif columns is not None and not done:
            if line == b'\\.':
                done = True
                continue
            fields = line.split(b'\t')
            require(len(fields) == len(columns) and len(result) < MAX_FILES)
            require(re.fullmatch(rb'[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}', fields[key]))
            name = fields[key].replace(b'-', b'').decode('ascii')
            require(name not in result and re.fullmatch(rb'[1-9][0-9]{0,17}', fields[size]))
            result[name] = int(fields[size])
    require(done)
    return result


@contextmanager
def pg_stream(pg, *args, data=None):
    cmd = [DOCKER, 'exec'] + (['-i'] if data else []) + ['--user', 'postgres', pg, *args]
    with sp.Popen(cmd, stdin=data or sp.DEVNULL, stdout=sp.PIPE, stderr=sp.DEVNULL, env=ENV) as child:
        try:
            yield child.stdout
            require(child.wait(timeout=60) == 0)
        except BaseException:
            child.kill()
            raise


def archive_rows(pg, dump):
    # The Docker CLI inherits the OS cursor. Buffered seek(0) could leave it past the header.
    with dump.open('rb', buffering=0) as data:
        require(data.read(5) == b'PGDMP')
        data.seek(0)
        with pg_stream(pg, 'pg_restore', '--exit-on-error', '--data-only', '-n', 'public',
                       '-t', 'files', '--file=-', data=data) as out:
            raw = out.read(MAX_SQL + 1)
            require(len(raw) <= MAX_SQL)
    return rows(raw)


def check_dump(pg, dump):
    # Unlike --list, read/decompress the complete archive. No DB connection.
    with dump.open('rb') as data, pg_stream(pg, 'pg_restore', '--exit-on-error',
                                           '-f', '/dev/null', data=data) as out:
        require(not out.read(1))


def sync_dir(path):
    if os.name == 'posix':
        fd = os.open(path, os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def save(stream, path, limit):
    digest = hashlib.sha256()
    size = 0
    with open(path, 'xb', opener=lambda p, flags: os.open(p, flags, 0o600)) as out:
        while block := stream.read(1024 * 1024):
            size += len(block)
            require(size <= limit and shutil.disk_usage(path.parent).free >= RESERVE + len(block))
            digest.update(block)
            out.write(block)
        out.flush()
        os.fsync(out.fileno())
    return [size, digest.hexdigest()]


@contextmanager
def blob(src, key, size):
    # The API controls the shard directory. Pin it before opening the object.
    shard = src / key[:2]
    if os.name == 'posix':
        parent = os.open(shard, os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            fd = os.open(key, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        finally:
            os.close(parent)
    else:  # Offline Windows tests only; CLI requires Linux.
        require(stat.S_ISDIR(shard.lstat().st_mode) and stat.S_ISREG((shard / key).lstat().st_mode))
        fd = os.open(shard / key, os.O_RDONLY | os.O_BINARY)
    with os.fdopen(fd, 'rb') as f:
        st = os.fstat(fd)
        require(stat.S_ISREG(st.st_mode) and st.st_nlink == 1 and st.st_size == size)
        yield f
        end = os.fstat(fd)
        require(end.st_size == size and st.st_mtime_ns == end.st_mtime_ns)


def manifest(name, install, db, files):
    return json.dumps(dict(version=1, snapshot=name, install=install, database=db, files=files),
                      sort_keys=True, separators=(',', ':')).encode('ascii')


def export(stage, name, install, pg, src):
    dump = stage / 'db.dump'
    with pg_stream(pg, 'pg_dump', '-Fc', '--no-owner', '--no-privileges', '--no-password',
                   '--lock-wait-timeout=30s', '-U', 'vkapp', '-d', 'vkdb') as stream:
        db = save(stream, dump, MAX_BYTES)
    entries = archive_rows(pg, dump)
    total = sum(entries.values())
    require(total + db[0] <= MAX_BYTES and shutil.disk_usage(stage).free >= RESERVE + total)
    files = stage / 'files'
    files.mkdir(mode=0o700)
    hashes = {}
    for key, size in entries.items():
        shard = files / key[:2]
        shard.mkdir(mode=0o700, exist_ok=True)
        with blob(src, key, size) as stream:
            hashes[key] = save(stream, shard / key, size)
        require(hashes[key][0] == size)
    for shard in files.iterdir():
        sync_dir(shard)
    sync_dir(files)
    save(io.BytesIO(manifest(name, install, db, hashes)), stage / 'manifest.json', MAX_SQL)
    sync_dir(stage)
    return entries


def fingerprint(path, limit):
    size = private(path)
    require(0 < size <= limit)
    with path.open('rb') as stream:
        return [size, hashlib.file_digest(stream, 'sha256').hexdigest()]


def inventory(folder, name, install):
    private(folder, True)
    require({p.name for p in folder.iterdir()} == {'db.dump', 'manifest.json', 'files'})
    meta = folder / 'manifest.json'
    require(private(meta) <= MAX_SQL)
    db = fingerprint(folder / 'db.dump', MAX_BYTES)
    remaining = MAX_BYTES - db[0]
    files = folder / 'files'
    private(files, True)
    hashes = {}
    for shard in files.iterdir():
        require(re.fullmatch('[a-f0-9]{2}', shard.name))
        private(shard, True)
        require(any(shard.iterdir()))
        for path in shard.iterdir():
            require(len(hashes) < MAX_FILES and re.fullmatch(shard.name + '[a-f0-9]{30}', path.name))
            hashes[path.name] = fingerprint(path, remaining)
            remaining -= hashes[path.name][0]
    require(meta.read_bytes() == manifest(name, install, db, hashes))
    return {k: v[0] for k, v in hashes.items()}


def verify(folder, name, install, pg, entries=None):
    actual = inventory(folder, name, install)
    dump = folder / 'db.dump'
    require(actual == (archive_rows(pg, dump) if entries is None else entries))
    check_dump(pg, dump)


def move_new(src, dst):
    if os.name == 'nt':
        src.rename(dst)  # Windows rename already rejects existing targets.
        return
    # Linux rename(2) alone could replace an existing empty directory.
    import ctypes
    rename = ctypes.CDLL(None, use_errno=True).renameat2
    rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    if rename(-100, os.fsencode(src), -100, os.fsencode(dst), 1):  # AT_FDCWD, RENAME_NOREPLACE
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err))


def retain(existing, install):
    # Count the newly durable snapshot. Never let a damaged, foreign or
    # incomplete lookalike evict a good one. Leave partial runs for review.
    if len(existing) < KEEP:
        return
    kept = 1
    for old in reversed(existing):
        try:
            entries = inventory(old, old.name, install)
        except (ValueError, FileNotFoundError):
            continue
        if kept < KEEP:
            kept += 1
            continue
        retired = old.with_name('.retired-' + old.name)
        move_new(old, retired)
        sync_dir(old.parent)
        # Only unlink individually verified names, never recursively prune.
        files = retired / 'files'
        for key in entries:
            (files / key[:2] / key).unlink()
        for shard in {key[:2] for key in entries}:
            (files / shard).rmdir()
        files.rmdir()
        (retired / 'db.dump').unlink()
        (retired / 'manifest.json').unlink()
        retired.rmdir()
        sync_dir(old.parent)


def run(verify_latest):
    install = identity()
    pg, src = source(install)
    store = ROOT / 'backups'
    if not verify_latest:
        store.mkdir(mode=0o700, exist_ok=True)
        sync_dir(ROOT)
    private(store, True)
    existing = sorted(p for p in store.iterdir() if re.fullmatch(install + r'-[0-9]{8}T[0-9]{12}Z', p.name))
    if verify_latest:
        require(existing)
        verify(existing[-1], existing[-1].name, install, pg)
        return
    name = install + '-' + datetime.now(timezone.utc).strftime('%Y%m%dT%H%M%S%fZ')
    target = store / name
    require(not existing or existing[-1] < target)
    require(shutil.disk_usage(store).free > RESERVE)
    stage = Path(tempfile.mkdtemp(prefix='.partial-', dir=store))
    try:
        entries = export(stage, name, install, pg, src)
        verify(stage, name, install, pg, entries)
        require(identity() == install and source(install) == (pg, src))
        move_new(stage, target)
    except BaseException:
        if stage.exists():
            shutil.rmtree(stage)
        raise
    sync_dir(store)
    retain(existing, install)


def interrupt(*_):
    raise TimeoutError


@contextmanager
def guard():
    require(sys.platform == 'linux' and os.geteuid() == 0 and Path.cwd() == ROOT
            and ROOT.resolve(strict=True) == ROOT)
    import fcntl
    root = ROOT.lstat()
    require(root.st_uid == 0 and not root.st_mode & 0o022)
    fd = os.open(ROOT, os.O_DIRECTORY | os.O_NOFOLLOW)
    mask = os.umask(0o077)
    previous = signal.signal(signal.SIGALRM, interrupt)
    term = signal.signal(signal.SIGTERM, interrupt)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        signal.alarm(3600)
        yield
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, previous)
        signal.signal(signal.SIGTERM, term)
        os.umask(mask)
        os.close(fd)


class Parser(argparse.ArgumentParser):
    def error(self, message):
        # Do not echo arbitrary arguments into the journal.
        raise ValueError


def main(argv=None):
    verify_latest = False
    try:
        parser = Parser(prog='backup.py', allow_abbrev=False)
        parser.add_argument('--verify-latest', action='store_true')
        verify_latest = parser.parse_args(argv).verify_latest
        with guard():
            # A killed updater releases flock before systemd can recover the selected generation.
            require(not os.path.lexists(ROOT / 'update.pending'))
            run(verify_latest)
    except (Exception, KeyboardInterrupt) as exc:
        # Source line numbers only: never disclose command arguments or database rows.
        trace = exc.__traceback__
        locations = []
        while trace:
            if trace.tb_frame.f_code.co_filename == __file__:
                locations.append(str(trace.tb_lineno))
            trace = trace.tb_next
        if os.environ.get('VK_SETUP_TRACE') == 'lines':
            print('CHECK ' + '.'.join(locations[:10]))
        print('VERIFY_FAILED' if verify_latest else 'BACKUP_FAILED')
        return 1
    print('VERIFY_OK' if verify_latest else 'BACKUP_OK')
    return 0


if __name__ == '__main__':
    sys.exit(main())