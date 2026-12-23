"""Client fixture, separate from backups. Exercises opaque storage, not the native MLS client."""
import base64
import hashlib
import http.client
import ipaddress
import json
import os
from pathlib import Path
import secrets
import socket
import ssl
import sys
import traceback

from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from snapshot import ROOT, SOURCE, RESTORE, require, docker, identities

CLIENT = ROOT/'client-fixture.json'
MESSAGE = 'После восстановления: тестовый файл и текст. Ёжик на связи.'


def address(service):
    obj = json.loads(docker('inspect', f'{project}-{service}-1'))[0]
    nets = obj['NetworkSettings']['Networks']
    require(list(nets) == [project+'_default'], 'unexpected network')
    ip = ipaddress.ip_address(nets[project+'_default']['IPAddress'])
    require(ip in ipaddress.ip_network('172.29.231.0/28'), 'not a private lab address')
    return str(ip)


class LabConnection(http.client.HTTPSConnection):
    def connect(self):
        sock = socket.create_connection((edge, 18443), timeout=12)
        self.sock = tls.wrap_socket(sock, server_hostname='lite.invalid')


def call(path, session=None, data=None, binary=False):
    if path == '/auth/register':
        require(project == SOURCE, 'no registration in restored DB')
        connection = http.client.HTTPConnection(address('api'), 8080, timeout=10)
    else:
        connection = LabConnection('lite.invalid', 18443, timeout=12, context=tls)
    headers = {'Content-Type': 'application/octet-stream' if isinstance(data, bytes) else 'application/json'}
    if session:
        headers['Authorization'] = 'Bearer ' + session['token']
    body = data if data is None or isinstance(data, bytes) else json.dumps(data).encode()
    try:
        connection.request('GET' if body is None else 'POST', '/api/v1'+path, body=body, headers=headers)
        response = connection.getresponse()
        require(200 <= response.status < 300, 'HTTP_'+str(response.status))
        raw = response.read()
        return raw if binary else (json.loads(raw) if raw else None)
    finally:
        connection.close()


def create():
    require(project == SOURCE and not CLIENT.exists(), 'one-shot local client only')
    owner = call('/auth/login', data=json.loads(Path('owner.json').read_text()))
    guild = call('/guilds', owner, {'name': 'PersistenceLab'})
    gid = guild['guild']['id']
    cid = next(c['id'] for c in guild['channels'] if c['kind'] == 'text')
    invite = call('/guilds/'+gid+'/invites', owner, {})['code']
    account = {'username': 'peer'+secrets.token_hex(4), 'password': secrets.token_urlsafe(27)}
    friend = call('/auth/register', data={**account, 'invite_code': invite})
    device = call('/devices', owner, {'name': 'Lab fixture', 'key_packages': []})
    key = AESGCM.generate_key(bit_length=256)
    cipher = AESGCM(key)
    def encrypt(data):
        nonce = secrets.token_bytes(12)
        return nonce + cipher.encrypt(nonce, data, cid.encode())
    data = secrets.token_bytes(1048576)
    message = {'body': MESSAGE, 'sha256': hashlib.sha256(data).hexdigest()}
    base = '/channels/'+cid
    uploaded = call(base+'/attachments', owner, encrypt(data))
    message['attachment'] = uploaded['id']
    opaque = base64.b64encode(encrypt(json.dumps(message).encode())).decode()
    sent = call(base+'/messages', owner, {**device, 'epoch': 1, 'ciphertext': opaque})
    with CLIENT.open('x') as out:
        json.dump({'credentials': account, 'friend': friend['user']['id'], 'key': key.hex(), 'guild': gid,
                   'channel': cid, 'message': sent['id'], 'sha256': message['sha256']}, out)
    call('/auth/logout', owner, {})
    call('/auth/logout', friend, {})
    print('SEEDED')


def check():
    state = json.loads(CLIENT.read_text())
    peer = call('/auth/login', data=state['credentials'])
    require(peer['user']['id'] == state['friend'], 'account mismatch')
    require(state['guild'] in [g['guild']['id'] for g in call('/guilds', peer)], 'membership mismatch')
    cid = state['channel']
    page = call('/channels/'+cid+'/messages', peer)['messages']
    require(len(page) == 1 and page[0]['id'] == state['message'], 'message mismatch')
    cipher = AESGCM(bytes.fromhex(state['key']))
    def decrypt(data):
        return cipher.decrypt(data[:12], data[12:], cid.encode())
    message = json.loads(decrypt(base64.b64decode(page[0]['ciphertext'], validate=True)))
    require(message['body'] == MESSAGE, 'text mismatch')
    payload = decrypt(call('/files/'+message['attachment'], peer, binary=True))
    require(len(payload) == 1048576 and hashlib.sha256(payload).hexdigest() == message['sha256'] == state['sha256'], 'file mismatch')
    call('/auth/logout', peer, {})
    print('FRESH_LOGIN_MEMBERSHIP_TEXT_FILE_OK', len(payload))


if __name__ == '__main__':
    os.umask(0o077)
    require(os.getuid() == 0 and Path.cwd() == ROOT and ROOT.stat().st_mode & 0o077 == 0, 'not lab')
    try:
        project = {'seed': SOURCE, 'source': SOURCE, 'restored': RESTORE}[sys.argv[1]]
        identities(project)
        require(docker('network', 'inspect', project+'_default', '--format', '{{.Internal}}') == 'true', 'not internal')
        edge = address('edge')
        tls = ssl.create_default_context(cafile='cert/ca.pem')
        tls.load_cert_chain('client.pem', 'client.key')
        require(call('/instance')['name'] == 'VorkiriLiteLab', 'wrong lab')
        if sys.argv[1] == 'seed':
            create()
        check()
    except Exception as exc:
        print('CHECK_FAILED', type(exc).__name__, str(exc) if type(exc) is ValueError and str(exc).startswith('HTTP_') else '',
              [f.lineno for f in traceback.extract_tb(exc.__traceback__) if f.filename == __file__])
        raise SystemExit(1) from None
