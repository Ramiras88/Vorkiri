"""Launch an offline API on restored data. For trusted, idle synthetic labs only.

The extra containers use the restored PostgreSQL network namespace. The only
listener on the isolated bridge is the mTLS gateway; no host ports are bound.
The original API, database, files and Docker networks are not reconfigured.
"""
from contextlib import contextmanager
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import tempfile
import time
from urllib.parse import urlunsplit

from restore_check import ROOT, docker, drill, require

LABEL = 'io.vorkiri.restore-api'
ID = '[a-f0-9]{64}'


def bridge_ip(value):
    addr = ipaddress.IPv4Address(value)
    require(any(addr in ipaddress.ip_network(block) for block in
                ('10.0.0.0/8', '172.16.0.0/12', '192.168.0.0/16')))
    return str(addr)


def inspect(kind, ident, fmt):
    return docker('inspect', '--type', kind, '--format', fmt, ident).decode()


@contextmanager
def resource(key, role, *args):
    name = 'vk-restore-' + key + '-' + role
    label = LABEL + '=' + key + '-' + role
    kind = 'network' if role == 'net' else 'container'
    if kind == 'network':
        create = ['network', 'create', '--internal', '--driver', 'bridge', '--label', label, name]
        listing = ['network', 'ls', '-q', '--no-trunc']
        fmt = '{{.Id}} {{.Name}} {{index .Labels "' + LABEL + '"}}'
    else:
        create = ['run', '-d', '--name', name, '--label', label, *args]
        listing = ['ps', '-aq', '--no-trunc']
        fmt = '{{.Id}} {{.Name}} {{index .Config.Labels "' + LABEL + '"}}'
    listing += ['--filter', 'label=' + label]
    require(not docker(*listing))
    expected = None

    def owned(ident):
        require(re.fullmatch(ID, ident) and (expected is None or ident == expected))
        require(inspect(kind, ident, fmt).split() ==
                [ident, name if kind == 'network' else '/' + name, key + '-' + role])

    try:
        result = docker(*create).decode()
        require(re.fullmatch(ID, result))
        expected = result
        owned(expected)
        yield expected
    finally:
        # A timed-out create may still have allocated its object.
        found = docker(*listing).decode().split()
        if expected or found:
            require(len(found) == 1)
            owned(found[0])
            docker(kind, 'rm', *(['-f'] if kind == 'container' else []), found[0])
        require(not docker(*listing))


@contextmanager
def service(key, role, pg, image, args):
    require(role in ('api', 'edge') and re.fullmatch('sha256:' + ID, image))
    require(re.fullmatch(ID, pg))
    options = ['--pull', 'never', '--network', 'container:' + pg, '--read-only',
               '--cap-drop', 'ALL', '--security-opt', 'no-new-privileges',
               '--memory', '256m', '--memory-swap', '256m', '--pids-limit', '96',
               '--tmpfs', '/tmp:rw,noexec,nosuid,size=12m', '--log-driver', 'none']
    if role == 'edge':
        # nginx prepares its temporary directories and drops to its worker user.
        options += ['--cap-add', 'CHOWN', '--cap-add', 'SETGID', '--cap-add', 'SETUID']
    command = ['-g', 'daemon off;'] if role == 'edge' else []
    with resource(key, role, *options, *args, image, *command) as ident:
        require(inspect('container', ident, '{{.HostConfig.NetworkMode}}') == 'container:' + pg)
        yield ident


def source_image(backup, install, role):
    name = 'vorkiri-' + role + '-1'
    record = backup.inspect('container', name)
    require(record['Name'] == '/' + name and record['Labels'].get(backup.LABEL) == install)
    require(record['Labels'].get('com.docker.compose.service') == role)
    return inspect('container', record['Id'], '{{.Image}}')


def recovered(backup, callback):
    key = secrets.token_hex(16)
    install = backup.identity()
    api_image = source_image(backup, install, 'api')
    gateway_image = source_image(backup, install, 'edge')

    def probe(pg, volume, directory):
        addresses = json.loads(inspect('container', pg, '{{json .NetworkSettings.Networks}}'))
        attachment, = addresses.values()
        require(attachment['NetworkID'] == network)
        ip = bridge_ip(attachment['IPAddress'])
        require(inspect('container', pg, '{{len .HostConfig.PortBindings}}') == '0')
        # The recovery copy needs readable shards and a writable root, not root-owned 0600 files.
        for item in [*directory.glob('*/*'), *directory.iterdir(), directory]:
            require(not item.is_symlink())
            os.chown(item, 10001, 10001)
        with tempfile.TemporaryDirectory(dir='/run') as temp:
            env = Path(temp) / 'api.env'
            conf = Path(temp) / 'edge.conf'
            password = secrets.token_hex(32)
            with tempfile.TemporaryFile(dir=temp) as sql:
                sql.write(f"ALTER ROLE vkapp PASSWORD '{password}';\n".encode())
                sql.seek(0)
                docker('exec', '-i', pg, 'psql', '-Xq', '-v', 'ON_ERROR_STOP=1',
                       '-U', 'postgres', '-d', 'vkdb', stream=sql)
            dsn = urlunsplit(('postgres', 'vkapp:' + password + '@127.0.0.1:5432', '/vkdb', '', ''))
            env.write_text(f'SIVRYN_DATABASE_URL={dsn}\n'
                           'SIVRYN_BIND=127.0.0.1:8080\nSIVRYN_REGISTRATION=invite_only\n'
                           'SIVRYN_LIVEKIT_URL=wss://localhost:7880\nSIVRYN_DOWNLOAD_REPO=\n'
                           'LIVEKIT_API_KEY=' + secrets.token_hex(12) + '\nLIVEKIT_API_SECRET=' + secrets.token_hex(32) + '\n')
            text = (ROOT / 'edge.conf').read_text()
            require('ssl_verify_client on;' in text and 'http://api:8080' in text)
            conf.write_text(text.replace('http://api:8080', 'http://127.0.0.1:8080')
                            .replace('http://rtc:7880', 'http://127.0.0.1:7880'))
            # This gateway uses the original synthetic server identity, never client credentials.
            args = ['--env-file', str(env), '-v', volume + ':/data/files']
            edge = ['--entrypoint', 'nginx', '-v', str(ROOT / 'cert') + ':/cert:ro',
                    '-v', str(conf) + ':/etc/nginx/nginx.conf:ro']
            with service(key, 'api', pg, api_image, args) as api, service(key, 'edge', pg, gateway_image, edge) as gateway:
                for _ in range(35):
                    require(inspect('container', api, '{{.State.Running}}') == 'true')
                    require(inspect('container', gateway, '{{.State.Running}}') == 'true')
                    try:
                        docker('exec', api, '/usr/local/bin/sivryn-server', 'healthcheck')
                    except subprocess.CalledProcessError:
                        pass
                    else:
                        # Only the pre-login TCP check can return False. Never replay a failed login or write.
                        if callback(ip):
                            return
                    time.sleep(1)
                raise TimeoutError

    with resource(key, 'net') as network:
        require(inspect('network', network, '{{.Internal}} {{.Driver}}') == 'true bridge')
        return drill(backup, probe=probe, network=network)
