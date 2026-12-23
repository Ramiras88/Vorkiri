"""Offline API image switch for permanent Vorkiri installations (Linux, root).

A different generation of BOTH volumes is selected by a single .env replace.
Never run a candidate against the old generation or revert after admitting writes.
"""
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import socket
import ssl
import stat
import subprocess as sp
import sys
import tempfile
import time

ROOT = Path('/opt/vorkiri')
ID = r'[0-9a-f]{32}'
SHA = r'sha256:[0-9a-f]{64}'
LABEL = 'io.vorkiri.install'
GENERATION = 'io.vorkiri.generation'


def require(ok):
    if not ok:
        raise ValueError('update precondition failed')


def signal_ip(signal):
    match = re.fullmatch(r'wss://([0-9.]+):18443', signal)
    require(match)
    return str(ipaddress.IPv4Address(match[1]))


def settings(raw, key):
    require(re.fullmatch(ID, key) and len(raw) <= 4096 and raw.endswith(b'\n'))
    values = {}
    for line in raw.decode('utf8').splitlines():
        match = re.fullmatch(r'VK_(API_IMAGE|PG_IMAGE|EDGE_IMAGE|RTC_IMAGE|NAME|SIGNAL|DB_VOLUME|FILES_VOLUME)="([^"$`\\]+)"', line)
        require(match and match[1] not in values)
        values[match[1]] = match[2]
    for role in ('pg', 'edge', 'rtc', 'api'):
        image = values.get(role.upper() + '_IMAGE', '')
        require(image == 'vorkiri-' + role + ':' + key or (role == 'api' and re.fullmatch(SHA, image)))
    require(values.get('NAME'))
    signal_ip(values.get('SIGNAL', ''))
    db = re.fullmatch(r'vorkiri_db(_' + ID + r')?', values.get('DB_VOLUME', ''))
    require(db and values.get('FILES_VOLUME') == 'vorkiri_files' + (db[1] or ''))
    return values


def select(raw, key, image, generation):
    values = settings(raw, key)
    require(re.fullmatch(SHA, image) and re.fullmatch(ID, generation))
    require(image != values['API_IMAGE'] and not values['DB_VOLUME'].endswith('_' + generation))
    values.update(API_IMAGE=image, DB_VOLUME='vorkiri_db_' + generation, FILES_VOLUME='vorkiri_files_' + generation)
    return ''.join(f'VK_{k}="{v}"\n' for k, v in values.items()).encode('utf8')


def sync(path):
    if os.name == 'posix':
        fd = os.open(path, os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def atomic(path, data):
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as out:
        out.write(data)
        out.flush()
        os.fsync(out.fileno())
    os.replace(out.name, path)
    sync(path.parent)


def read(path, limit=65536):
    st = path.lstat()
    require(stat.S_ISREG(st.st_mode) and st.st_nlink == 1 and 0 < st.st_size <= limit)
    if os.name == 'posix':
        require(st.st_uid == os.geteuid() and stat.S_IMODE(st.st_mode) == 0o600)
    return path.read_bytes()


def note(stage):
    print(stage, flush=True)


class Transaction:
    def __init__(self, key, old, new, generation):
        require(re.fullmatch(ID, key) and re.fullmatch(ID, generation))
        require(re.fullmatch(SHA, old) and re.fullmatch(SHA, new) and old != new)
        self.key, self.old, self.new, self.gen = key, old, new, generation
        self.pending = ROOT / 'update.pending'
        self.env = ROOT / '.env'

    def mark(self, phase):
        record = [self.key, self.old, self.new, self.gen, self.original.decode(), phase]
        atomic(self.pending, json.dumps(record).encode())

    def finish(self, result):
        atomic(ROOT / 'update.last', (result + '\n').encode())
        self.pending.unlink()
        sync(ROOT)
        return result

    def apply(self):
        require(not os.path.lexists(self.pending))
        self.original = read(self.env)
        target = select(self.original, self.key, self.new, self.gen)
        self.mark('closed')
        try:
            note('PAUSING')
            self.pause()
            note('BACKUP')
            self.snapshot()
            note('COPYING')
            self.clone()
            require(read(self.env) == self.original)
            atomic(self.env, target)
            note('CANDIDATE')
            self.start(self.new)
            self.verify(self.new)
        except BaseException as exc:
            failure('CANDIDATE_REJECTED', exc)
            return self.recover()
        # Once the gateway can have accepted a write, retry forward only.
        self.mark('opening')
        note('OPENING')
        self.open_edge()
        return self.finish('UPDATED')

    def recover(self):
        key, old, new, gen, raw, phase = json.loads(read(self.pending))
        require([key, old, new, gen] == [self.key, self.old, self.new, self.gen])
        self.original = raw.encode()
        target = select(self.original, key, new, gen)
        require(phase in ('closed', 'opening') and read(self.env) in (self.original, target))
        if phase == 'closed':
            note('ROLLBACK')
            atomic(self.env, self.original)
            self.start(old)
            self.verify(old)
            self.open_edge()
            return self.finish('ROLLED_BACK')
        require(read(self.env) == target)
        note('RESUME_OPENING')
        self.verify(new)
        self.open_edge()
        return self.finish('UPDATED')


def run(*args, timeout=90):
    p = sp.run(args, check=True, timeout=timeout, env={'PATH': '/usr/sbin:/usr/bin:/sbin:/bin',
               'HOME': '/root', 'LC_ALL': 'C.UTF-8'}, stdin=sp.DEVNULL, capture_output=True)
    return p.stdout.decode().strip()


def docker(*args):
    return run('/usr/bin/docker', '-H', 'unix:///run/docker.sock', *args)


def compose(*args):
    cmd = ['compose', '--env-file', '.env', '-p', 'vorkiri', '-f', 'compose.yaml']
    profile = read(ROOT / 'profile')
    require(profile in (b'lite', b'standard'))
    if profile == b'standard':
        cmd += ['-f', 'standard.yaml']
    docker(*cmd, *args)


def inspect(kind, name):
    return backup.inspect(kind, name)


def fields(kind, ident, *names):
    # Docker omits optional image keys entirely in some image stores.
    def field(name):
        if kind == 'image' and name in ('Config.Cmd', 'Config.Volumes', 'Config.Healthcheck'):
            return '{{json (index .Config "' + name.split('.')[1] + '")}}'
        return '{{json .' + name + '}}'
    fmt = '[' + ','.join(map(field, names)) + ']'
    return json.loads(docker(kind, 'inspect', '-f', fmt, ident))


def container(key, service, running=True):
    name = 'vorkiri-' + service + '-1'
    c = inspect('container', name)
    labels = c['Labels']
    require(c['Name'] == '/' + name and re.fullmatch('[a-f0-9]{64}', c['Id'])
            and labels.get(LABEL) == key and labels.get('com.docker.compose.project') == 'vorkiri'
            and labels.get('com.docker.compose.service') == service and (running is None or c['Running'] is running))
    return c['Id']


def inventory(folder):
    # The supported stock cluster has no tablespaces, symlinks, sockets or nested mounts when cold.
    result = {}
    def visit(path):
        s = path.lstat()
        require(s.st_dev == device and len(result) < 400000 and not path.is_symlink())
        rel = str(path.relative_to(folder))
        meta = (s.st_mode, s.st_uid, s.st_gid)
        if stat.S_ISDIR(s.st_mode):
            result[rel] = meta
            for child in path.iterdir():
                visit(child)
        else:
            require(stat.S_ISREG(s.st_mode) and s.st_nlink == 1)
            with path.open('rb') as f:
                result[rel] = (*meta, s.st_size, hashlib.file_digest(f, 'sha256').digest())
    device = folder.lstat().st_dev
    visit(folder)
    return result


def volume(key, name):
    doc = inspect('volume', name)
    path = backup.VOLUMES / name / '_data'
    labels = doc['Labels']
    require(doc['Name'] == name and labels.get(LABEL) == key and not doc['Options']
            and doc['Driver'] == doc['Scope'] == 'local' and doc['Mountpoint'] == str(path)
            and path.resolve(strict=True) == path and path.is_dir())
    if name.count('_') == 2:
        require(labels.get(GENERATION) == name.rsplit('_', 1)[1])
    return path


def validate_image(ref):
    ident, arch, system, user, entry, cmd, volumes, health = fields(
        'image', ref, 'Id', 'Architecture', 'Os', 'Config.User', 'Config.Entrypoint',
        'Config.Cmd', 'Config.Volumes', 'Config.Healthcheck')
    require(arch == 'amd64' and system == 'linux' and user == 'sivryn' and not cmd and not volumes
            and not health and entry == ['/usr/local/bin/sivryn-server'] and re.fullmatch(SHA, ident))
    return ident


def checked_stack(key, image):
    values = settings(read(ROOT / '.env'), key)
    for role in ('pg', 'api', 'edge', 'rtc'):
        cid = container(key, role, None if role == 'edge' else True)
        img, policy, priv, ports = fields('container', cid, 'Image', 'HostConfig.RestartPolicy.Name',
                                           'HostConfig.Privileged', 'HostConfig.PortBindings')
        require(policy == 'unless-stopped' and not priv and (role not in ('pg', 'api') or not ports))
        require([img] == fields('image', values[role.upper() + '_IMAGE'], 'Id'))
        if role == 'api':
            require(img == image)
    pg, files = backup.source(key)
    require(fields('container', pg, 'State.Health.Status') == ['healthy'])
    require(fields('network', 'vorkiri_default', 'Internal') == [True])
    return pg, files


def ready(key, image):
    pg, files = checked_stack(key, image)
    api = container(key, 'api')
    for _ in range(25):
        try:
            docker('exec', api, '/usr/local/bin/sivryn-server', 'healthcheck')
            break
        except sp.CalledProcessError:
            time.sleep(1)
    else:
        raise TimeoutError
    # Probe the same port/address as nginx, not just the image's configured localhost port.
    import http.client
    networks, = fields('container', api, 'NetworkSettings.Networks')
    require(set(networks) == {'vorkiri_default'})
    addr = ipaddress.IPv4Address(networks['vorkiri_default']['IPAddress'])
    require(addr.is_private and not addr.is_loopback and not addr.is_link_local and not addr.is_unspecified)
    conn = http.client.HTTPConnection(str(addr), 8080, timeout=6)
    try:
        conn.request('GET', '/api/v1/instance')
        res = conn.getresponse()
        require(res.status == 200)
        obj = json.loads(res.read(8192))
        require(obj['name'] == settings(read(ROOT / '.env'), key)['NAME'] and obj['registration'] == 'invite_only')
    finally:
        conn.close()
    return pg, files


def db_state(pg):
    # Server startup runs SQLx migrations. For this release reject changes to the migration history
    # or any stored row, including sessions, device records and encrypted message envelopes.
    query = "SELECT tablename FROM pg_tables WHERE schemaname='public' ORDER BY tablename"
    args = ('exec', pg, 'psql', '-XAtq', '-v', 'ON_ERROR_STOP=1', '-U', 'vkapp', '-d', 'vkdb', '-c')
    tables = docker(*args, query).splitlines()
    require({'_sqlx_migrations', 'messages', 'files', 'users'} <= set(tables) and len(tables) <= 100)
    require(all(re.fullmatch('[a-z_][a-z0-9_]{0,62}', name) for name in tables))
    # Only fixed-format aggregates reach the host, never account or message data.
    union = ' UNION ALL '.join(
        "SELECT '" + name + "', count(*), coalesce(sum(hashtextextended(row_to_json(t)::text, 0)::numeric),0) "
        'FROM public."' + name + '" t' for name in tables)
    return hashlib.sha256(docker(*args, union + ' ORDER BY 1').encode()).hexdigest()


def quiet_stop(key, role):
    cid = container(key, role, None)
    docker('stop', '--time', '45', cid)
    require(container(key, role, False) == cid)


class Switch(Transaction):
    def pause(self):
        quiet_stop(self.key, 'edge')
        quiet_stop(self.key, 'api')

    def snapshot(self):
        backup.run(False)
        backup.run(True)
        pg, files = backup.source(self.key)
        self.rows = db_state(pg)
        self.blobs = inventory(files)
        quiet_stop(self.key, 'pg')
        require(fields('container', pg, 'State.ExitCode') == [0])

    def clone(self):
        # Never purge a volume here, even on failure. Old data stays detached and auditable.
        for kind, name in zip(('db', 'files'), backup.volume_names(self.key), strict=True):
            src = volume(self.key, name)
            require(not docker('ps', '-q', '--filter', 'volume=' + name))
            manifest = inventory(src)
            needed = sum(v[3] for v in manifest.values() if len(v) == 5)
            require(shutil.disk_usage(src).free > needed + backup.RESERVE)
            new = 'vorkiri_' + kind + '_' + self.gen
            require(new not in docker('volume', 'ls', '-q').splitlines())
            require(docker('volume', 'create', '--label', LABEL + '=' + self.key,
                           '--label', GENERATION + '=' + self.gen, new) == new)
            dst = volume(self.key, new)
            require(not any(dst.iterdir()) and not dst.samefile(src))
            run('/usr/bin/cp', '-a', '--reflink=auto', '--', str(src) + '/.', str(dst), timeout=900)
            run('/usr/bin/sync', '-f', str(dst), timeout=180)
            require(manifest == inventory(dst))

    def start(self, image):
        # Recover even after a partially completed Compose recreation. Never run two writers.
        quiet_stop(self.key, 'edge')
        values = settings(read(self.env), self.key)
        require(validate_image(values['API_IMAGE']) == image)
        for name in backup.volume_names(self.key):
            volume(self.key, name)
        # A rejecting candidate must not reconnect to the restored database.
        active = docker('ps', '-aq', '--no-trunc', '--filter', 'label=com.docker.compose.project=vorkiri',
                        '--filter', 'label=com.docker.compose.service=api').splitlines()
        for cid in active:
            require(re.fullmatch('[a-f0-9]{64}', cid) and inspect('container', cid)['Labels'].get(LABEL) == self.key)
            docker('stop', '--time', '45', cid)
            require(not inspect('container', cid)['Running'])
        for role in ('pg', 'api'):
            compose('up', '-d', '--no-build', '--pull', 'never', '--no-deps', '--force-recreate',
                    '--wait', '--wait-timeout', '55', role)

    def verify(self, image):
        pg, files = ready(self.key, image)
        if image == self.new:
            if hasattr(self, 'rows'):
                require(db_state(pg) == self.rows and inventory(files) == self.blobs)
            backup.run(True)
            # The data and backup checks can outlast the initial readiness probe.
            ready(self.key, image)

    def open_edge(self):
        # Restart reloads the nginx upstream address after Compose replaces API.
        cid = container(self.key, 'edge', None)
        docker('start', cid)
        require(container(self.key, 'edge') == cid)
        docker('exec', cid, 'nginx', '-t')
        # Check the published socket and server identity without sending a client identity or HTTP.
        host = signal_ip(settings(self.original, self.key)['SIGNAL'])
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        context.minimum_version = ssl.TLSVersion.TLSv1_3
        context.load_verify_locations(cadata=read(ROOT / 'cert/ca.pem').decode('ascii'))
        for attempt in range(5):
            try:
                conn = socket.create_connection(('127.0.0.1', 18443), timeout=3)
                break
            except ConnectionRefusedError:
                if attempt == 4:
                    raise
                time.sleep(1)
        with conn as sock, context.wrap_socket(sock, server_hostname=host):
            pass


SERVICE = 'vorkiri-recover.service'
SERVICE_SHA = '8ba239a1207d2edb2a132b9ab50d8b19be0747e06e50264f078bb5c620f94a54'


def validate_pair(current, new):
    require(re.fullmatch(SHA, new))
    old = validate_image(current)
    require(old != new and validate_image(new) == new)
    return old


def installation():
    key = backup.identity()
    require(read(ROOT / 'committed') == key.encode())
    compose_file = read(ROOT / 'compose.yaml')
    require(compose_file.count(key.encode()) == 6)
    standard = read(ROOT / 'standard.yaml')
    require(hashlib.sha256(compose_file.replace(key.encode(), b'0' * 32)).hexdigest() ==
            '6f5a65f43bd38d0e26d7c31cdd773df618243b991ce07ce8c6e79a729d89439c')
    require(hashlib.sha256(standard).hexdigest() == '3f1e20d9aee3cd2aea20ae9605383cbe82bc126b01396e9b556689ab73b9c023')
    require(hashlib.sha256(read(ROOT / 'edge.conf')).hexdigest() ==
            '12271d7102cdf03107490ad95045d89981e3b9938506a16cb192b2a2b436233f')
    settings(read(ROOT / '.env'), key)
    compose('config', '--quiet')
    return key


def preflight(new):
    require(not os.path.lexists(ROOT / 'update.pending'))
    key = installation()
    require(run('systemctl', 'is-enabled', SERVICE) == 'enabled')
    require(run('systemctl', 'is-active', 'vorkiri-backup.timer') == 'active')
    unit = Path('/etc/systemd/system') / SERVICE
    require(not unit.is_symlink() and hashlib.sha256(unit.read_bytes()).hexdigest() == SERVICE_SHA)
    require(run('systemctl', 'show', '-p', 'NeedDaemonReload', '--value', SERVICE) == 'no')
    old = validate_pair(settings(read(ROOT / '.env'), key)['API_IMAGE'], new)
    container(key, 'edge')
    ready(key, old)
    names = backup.volume_names(key)
    for name, role in zip(names, ('pg', 'api'), strict=True):
        require(docker('ps', '-aq', '--no-trunc', '--filter', 'volume=' + name) == container(key, role))
    used = sum(int(run('/usr/bin/du', '-sb', str(volume(key, name))).split()[0]) for name in names)
    require(min(shutil.disk_usage(p).free for p in (ROOT, backup.VOLUMES)) > backup.RESERVE + 2 * used)
    return Switch(key, old, new, secrets.token_hex(16))


def snapshot_settings(job):
    dest = ROOT / ('before-' + job.gen)
    dest.mkdir(mode=0o700)
    (dest / 'cert').mkdir(mode=0o700)
    backup.private(ROOT / 'cert', True)
    for name in ('.env', 'app.env', 'rtc.env', 'pg.env', 'rtc.yaml', 'compose.yaml', 'standard.yaml',
                 'edge.conf', 'profile', 'committed', 'install.id', 'cert/ca.pem', 'cert/server.pem', 'cert/server.key'):
        data = read(ROOT / name)
        atomic(dest / name, data)
        require(read(dest / name) == data)
    sync(dest)
    sync(ROOT)


def dispatch(args):
    if args == ['--recover']:
        key = installation()
        journal = ROOT / 'update.pending'
        if not os.path.lexists(journal):
            return 'NOTHING_PENDING'
        stored, old, new, gen, _, _ = json.loads(read(journal))
        require(stored == key)
        return Switch(key, old, new, gen).recover()
    require(len(args) == 2 and args[0] in ('--check', '--apply') and re.fullmatch(SHA, args[1]))
    job = preflight(args[1])
    if args[0] == '--check':
        return 'READY'
    # Only the supervised worker may go offline. Its failure activates the recovery unit.
    require(run('systemctl', 'show', 'vorkiri-update.service', '-p', 'MainPID', '--value') == str(os.getpid()))
    require(run('systemctl', 'show', 'vorkiri-update.service', '-p', 'OnFailure', '--value') == SERVICE)
    # An unhandled SIGTERM must count as failure even outside backup.guard().
    require(run('systemctl', 'show', 'vorkiri-update.service', '-p', 'Type', '--value') == 'oneshot')
    snapshot_settings(job)
    return job.apply()


def exit_code(args, result):
    return 3 if args[0] == '--apply' and result == 'ROLLED_BACK' else 0


def failure(label, exc):
    # Never log env, Docker output, credentials, command lines or DB rows.
    tb = exc.__traceback__
    frames = []
    while tb:
        if Path(tb.tb_frame.f_code.co_filename).name in ('update.py', 'backup.py'):
            frames.append(str(tb.tb_lineno))
        tb = tb.tb_next
    print(label, type(exc).__name__, '.'.join(frames), flush=True)


if __name__ == '__main__':
    try:
        require(sys.platform == 'linux' and sys.flags.isolated and os.geteuid() == 0)
        require(Path.cwd() == ROOT == ROOT.resolve(strict=True) and Path(__file__).resolve() == ROOT / 'update.py')
        require(ROOT.stat().st_uid == 0 and stat.S_IMODE(ROOT.stat().st_mode) == 0o700)
        read(ROOT / 'backup.py')
        sys.path.insert(0, str(ROOT))
        import backup
        with backup.guard():
            result = dispatch(sys.argv[1:])
        note(result)
        sys.exit(exit_code(sys.argv[1:], result))
    except Exception as exc:
        failure('UPDATE_STOPPED', exc)
        sys.exit(1)
