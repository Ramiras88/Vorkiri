"""One-use preparation, only in a NEW lab directory; never print credentials."""
import secrets
import os
import subprocess as sp
from pathlib import Path

IMAGES = {
    "api": "sha256:9e574b315f749c6d12408c7410739f41b36150977404860d3c3903e04efec13a",
    "pg": "sha256:5a7b763f3942d5a6fb42d1d966db8b86de69dfb6ebe7a95670231bc110622a9d",
    "rtc": "sha256:25cd902de7cacbd5f1f779f6a6ac1eae20ba8f56b0935934ce6b0ab80d1e3d20",
    "edge": "sha256:65645c7bb6a0661892a8b03b89d0743208a18dd2f3f17a54ef4b76fb8e2f2a10"
}


def run(*args, data=None):
    p = sp.run(args, input=data, capture_output=True, timeout=30)
    if p.returncode:
        raise SystemExit('Failed: ' + args[0] + ' ' + args[1])
    return p.stdout.decode().strip()


def new(name, content):
    with open(name, 'x', encoding='ascii') as f:
        f.write(content)


def prepare():
    if Path.cwd() != Path('/opt/vorkiri-lite-lab') or os.getuid() != 0:
        raise SystemExit('Only for the designated disposable lab')
    if run('docker', 'ps', '-aq') or run('docker', 'volume', 'ls', '-q'):
        raise SystemExit('Need an empty Docker instance')
    if set(run('docker', 'image', 'ls', '-aq', '--no-trunc').split()) != set(IMAGES.values()):
        raise SystemExit('Unexpected image set')
    for name, digest in IMAGES.items():
        run('docker', 'tag', digest, 'vklite27-' + name + ':offline')
    os.umask(0o077)
    key, secret = secrets.token_hex(12), secrets.token_hex(32)
    pw = secrets.token_hex(32)
    new('pg.env', f'POSTGRES_USER=vkowner\nPOSTGRES_DB=maintenance\nPOSTGRES_PASSWORD={secrets.token_hex(32)}\n')
    new('rtc.env', f'LIVEKIT_KEYS={key}: {secret}\n')
    dsn = 'postgres://' + 'vkapp:' + pw + '@pg:5432/vkdb'
    new('app.env', f'SIVRYN_DATABASE_URL={dsn}\nLIVEKIT_API_KEY={key}\nLIVEKIT_API_SECRET={secret}\n')
    Path('cert').mkdir()
    run('openssl', 'req', '-new', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1', '-subj', '/CN=LabCA', '-keyout', 'ca.key', '-out', 'cert/ca.pem')
    for role, usage in [('server', 'serverAuth'), ('client', 'clientAuth')]:
        dest = 'cert/server' if role == 'server' else 'client'
        run('openssl', 'req', '-new', '-newkey', 'rsa:2048', '-nodes', '-subj', '/CN=lite.invalid', '-keyout', dest+'.key', '-out', role+'.csr')
        new(role+'.ext', 'extendedKeyUsage='+usage+'\nsubjectAltName=DNS:lite.invalid\n')
        run('openssl', 'x509', '-req', '-in', role+'.csr', '-CA', 'cert/ca.pem', '-CAkey', 'ca.key', '-CAcreateserial', '-days', '1', '-extfile', role+'.ext', '-out', dest+'.pem')
    run('docker', 'compose', 'config', '-q')
    print('CONFIG_OK')


def initdb():
    if Path.cwd() != Path('/opt/vorkiri-lite-lab') or os.getuid() != 0:
        raise SystemExit('Wrong lab')
    pw = Path('app.env').read_text().split('vkapp:', 1)[1].split('@', 1)[0]
    if len(pw) != 64 or not pw.isalnum():
        raise SystemExit('Wrong lab credentials')
    sql = f"CREATE ROLE vkapp LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE PASSWORD '{pw}';\nCREATE DATABASE vkdb OWNER vkapp;\n"
    run('docker', 'compose', 'exec', '-T', 'pg', 'psql', '-X', '-v', 'ON_ERROR_STOP=1', '-U', 'vkowner', '-d', 'maintenance', data=sql.encode())
    print('DB_OK')


if __name__ == '__main__':
    import sys
    {'prepare': prepare, 'initdb': initdb}[sys.argv[1]]()
