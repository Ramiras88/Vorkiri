"""Guest half of the two-device recovery drill. Only on a dedicated test VM."""
import base64
from contextlib import contextmanager, ExitStack
import http.client
import ipaddress
import json
import os
from pathlib import Path
import socket
import ssl
import sys
import tempfile
from urllib.parse import urlsplit
from uuid import UUID

from cryptography.hazmat.primitives import serialization as ser

HERE = Path(__file__).resolve().parent
ROOT = Path('/opt/vorkiri')
RECEIPT = Path('/run/vk34-receipt')


def require(ok):
    if not ok:
        raise ValueError('lab check failed')


def exchange(**payload):
    # Only encrypted records and test identifiers cross the process boundary.
    print('VKLAB ' + json.dumps(payload, separators=(',', ':')), flush=True)
    line = sys.stdin.buffer.readline(256 * 1024)
    require(line.endswith(b'\n'))
    return json.loads(line)


def ident(value):
    require(str(UUID(value)) == value)
    return value


def tls(bundle, role, encoded):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_verify_locations(cadata=ssl.DER_cert_to_PEM_cert(base64.b64decode(bundle['roots'][0], validate=True)))
    key = ser.load_der_private_key(base64.urlsafe_b64decode(encoded), None)
    with tempfile.TemporaryDirectory(dir='/run') as temp:
        identity = Path(temp) / 'client.pem'
        identity.write_bytes(ssl.DER_cert_to_PEM_cert(base64.b64decode(bundle[role.lower()], validate=True)).encode()
                             + key.private_bytes(ser.Encoding.PEM, ser.PrivateFormat.PKCS8, ser.NoEncryption()))
        ctx.load_cert_chain(str(identity))
    return ctx


@contextmanager
def login(receipt, bundle, role, address):
    prefix, name, key, password = receipt['owner' if role == 'Host' else 'friend'].split('.')
    require(prefix == 'VK1' and role == name)
    ctx = tls(bundle, role, key)
    original = urlsplit(bundle['endpoint']).hostname
    token = None

    def api(route, data=None, expected=200, binary=False):
        # Dial the restored address but preserve the identity pinned by the original invitation.
        conn = http.client.HTTPSConnection(original, 18443, context=ctx, timeout=10)
        headers = {'Content-Type': 'application/json'}
        if token:
            headers['Authorization'] = 'Bearer ' + token
        if isinstance(data, bytes):
            headers['Content-Type'] = 'application/octet-stream'
            body = data
        else:
            body = json.dumps(data).encode() if data is not None else None
        try:
            with socket.create_connection((address, 18443), timeout=10) as raw:
                conn.sock = ctx.wrap_socket(raw, server_hostname=original)
                conn.request('POST' if data is not None else 'GET', '/api/v1' + route, body, headers)
                response = conn.getresponse()
                require(response.status == expected)
                content = response.read(256 * 1024)
                require(len(content) < 256 * 1024)
                return content if binary else (json.loads(content) if content else None)
        finally:
            conn.close()

    session = api('/auth/login', {'username': role, 'password': password})
    token = session['token']
    try:
        require(session['user']['username'] == role)
        uid = ident(session['user']['id'])
        view, = api('/guilds')
        require(bool(view['permissions'] & 1) == (role == 'Host'))
        require((view['guild']['owner_id'] == uid) == (role == 'Host'))
        channel, = [ident(c['id']) for c in view['channels'] if c['kind'] == 'text']
        yield api, uid, ident(view['guild']['id']), channel
    finally:
        api('/auth/logout', {}, 204)


def send(api, channel, device, encrypted):
    require(set(encrypted) == {'history', 'epoch', 'ciphertext'})
    require(encrypted['history'] and encrypted['ciphertext'])
    sent = api('/channels/' + channel + '/messages', dict(device_id=device, **encrypted), 201)
    require(sent['sender_device_id'] == device and sent['channel_id'] == channel)
    return ident(sent['id'])


def check(backup, restored):
    require(backup.private(RECEIPT) < 65536)
    receipt = json.loads(RECEIPT.read_bytes())
    bundle = json.loads(base64.b64decode(receipt['bundle'], validate=True))
    address = urlsplit(bundle['endpoint']).hostname
    require(ipaddress.IPv4Address(address).is_private and bundle['endpoint'] == 'https://' + address + ':18443')

    @contextmanager
    def both(ip):
        with ExitStack() as stack:
            a, owner, guild, channel = stack.enter_context(login(receipt, bundle, 'Host', ip))
            b, friend, gid, cid = stack.enter_context(login(receipt, bundle, 'Friend', ip))
            require(owner != friend and (guild, channel) == (gid, cid))
            yield a, b, (owner, friend, guild, channel)

    with both(address) as (a, b, original):
        owner, friend, _, channel = original
        messages = '/channels/' + channel + '/messages'
        devices = [ident(client('/devices', {'name': 'Recovery lab', 'key_packages': []}, 201)['device_id'])
                   for client in (a, b)]
        blob = base64.b64decode(exchange(host=owner, friend=friend, channel=channel)['blob'], validate=True)
        require(0 < len(blob) < 128 * 1024)
        uploaded = a('/channels/' + channel + '/attachments', blob, 201)
        file_id = ident(uploaded['id'])
        original_msg = send(a, channel, devices[0], exchange(file=file_id))
    with backup.guard():
        backup.run(False)

    def verify(ip):
        require(ip != address)
        try:
            with socket.create_connection((ip, 18443), timeout=2):
                pass
        except ConnectionRefusedError:
            return False
        with both(ip) as (host_api, friend_api, current):
            require(current == original)
            item = next(m for m in friend_api(messages)['messages'] if m['id'] == original_msg)
            require(item['author_id'] == owner and item['sender_device_id'] == devices[0])
            restored_blob = friend_api('/files/' + file_id, binary=True)
            require(blob == restored_blob)
            reply = exchange(message=item, blob=base64.b64encode(restored_blob).decode())
            response_id = send(friend_api, channel, devices[1], reply)
            response = next(m for m in host_api(messages)['messages'] if m['id'] == response_id)
            require(response['author_id'] == friend and response['sender_device_id'] == devices[1])
            ack = exchange(message=response)
            require(ack['ok'] is True and ack['bytes'] == len(blob) - 40)
        return True

    with backup.guard():
        counts = restored(backup, verify)
    return counts


if __name__ == '__main__':
    try:
        require(sys.argv[1:] == ['--disposable-lab'] and sys.flags.isolated and os.geteuid() == 0)
        require(Path.cwd() == ROOT and ROOT.resolve(strict=True) == ROOT)
        for path in (ROOT, ROOT / 'backup.py', HERE, HERE / 'restore_api.py', HERE / 'restore_check.py'):
            require(path.lstat().st_uid == 0 and not path.is_symlink() and not path.stat().st_mode & 0o022)
        os.umask(0o077)
        sys.path.insert(0, str(ROOT))
        import backup
        sys.path.insert(0, str(HERE))
        from restore_api import recovered
        print('HISTORY_RESTORED tables=%d messages=%d files=%d bytes=%d' % check(backup, recovered))
    except Exception as exc:
        tb = exc.__traceback__
        lines = []
        while tb:
            filename = Path(tb.tb_frame.f_code.co_filename).name
            if filename in ('check_history.py', 'restore_api.py', 'restore_check.py', 'backup.py'):
                lines.append(str(tb.tb_lineno))
            tb = tb.tb_next
        print('FAILED', type(exc).__name__, '.'.join(lines))
        sys.exit(1)
