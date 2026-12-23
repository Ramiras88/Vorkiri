"""One-shot setup in the installer's new private directory (umask 077)."""
import base64
import http.client
import json
import re
import secrets
from contextlib import ExitStack, closing
from datetime import datetime, timedelta, timezone
from ipaddress import IPv4Address, IPv4Network
from pathlib import Path
from uuid import UUID

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization as ser
from cryptography.hazmat.primitives.asymmetric import ec, ed25519
from cryptography.x509.oid import ExtendedKeyUsageOID as Usage, NameOID


def _new(path, data):
    with Path(path).open('xb') as f:
        f.write(data)


def _standard(data):
    return base64.b64encode(data).decode('ascii')


def _subject(name):
    return x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, name)])


def prepare(ip: str) -> dict:
    address = IPv4Address(ip)
    if address.is_unspecified or address.is_multicast or ip == '255.255.255.255':
        raise ValueError('Invalid endpoint')
    Path('cert').mkdir(mode=0o700)
    now = datetime.now(timezone.utc)
    issuer = _subject('Vorkiri CA ' + secrets.token_hex(12))
    ca_key = ec.generate_private_key(ec.SECP256R1())

    def issue(key, subject, usage=None):
        ca = usage is None
        pub = key.public_key()
        cert = (x509.CertificateBuilder().subject_name(subject).issuer_name(issuer)
                .public_key(pub).serial_number(x509.random_serial_number())
                .not_valid_before(now - timedelta(minutes=15))
                .not_valid_after(now + timedelta(days=3650))
                .add_extension(x509.BasicConstraints(ca, 0 if ca else None), critical=True)
                .add_extension(x509.SubjectKeyIdentifier.from_public_key(pub), critical=False)
                .add_extension(x509.AuthorityKeyIdentifier.from_issuer_public_key(ca_key.public_key()), critical=False)
                .add_extension(x509.KeyUsage(True, False, False, False, False, ca, ca, False, False), critical=True))
        if usage:
            cert = cert.add_extension(x509.ExtendedKeyUsage([usage]), critical=False)
        if usage == Usage.SERVER_AUTH:
            cert = cert.add_extension(x509.SubjectAlternativeName([x509.IPAddress(address)]), critical=False)
        return cert.sign(ca_key, hashes.SHA256())

    root = issue(ca_key, issuer)
    server_key = ec.generate_private_key(ec.SECP256R1())
    server = issue(server_key, _subject('Vorkiri'), Usage.SERVER_AUTH)
    _new('cert/ca.pem', root.public_bytes(ser.Encoding.PEM))
    _new('cert/server.pem', server.public_bytes(ser.Encoding.PEM))
    _new('cert/server.key', server_key.private_bytes(ser.Encoding.PEM, ser.PrivateFormat.PKCS8, ser.NoEncryption()))

    bundle = {'endpoint': f'https://{address}:18443', 'roots': [_standard(root.public_bytes(ser.Encoding.DER))]}
    codes = {}
    for role in ('Host', 'Friend'):
        key = ed25519.Ed25519PrivateKey.generate()
        leaf = issue(key, _subject(role), Usage.CLIENT_AUTH)
        bundle[role.lower()] = _standard(leaf.public_bytes(ser.Encoding.DER))
        der = key.private_bytes(ser.Encoding.DER, ser.PrivateFormat.PKCS8, ser.NoEncryption())
        encoded = base64.urlsafe_b64encode(der).decode('ascii').rstrip('=')
        codes[role] = f'VK1.{role}.{encoded}.{secrets.token_urlsafe(27)}'

    rtc_key, rtc_secret = secrets.token_hex(12), secrets.token_hex(32)
    from urllib.parse import urlunsplit
    dsn = urlunsplit(('postgres', 'vkapp:' + secrets.token_hex(32) + '@pg:5432', '/vkdb', '', ''))
    _new('pg.env', f'POSTGRES_USER=vkowner\nPOSTGRES_DB=maintenance\nPOSTGRES_PASSWORD={secrets.token_hex(32)}\n'.encode())
    _new('rtc.env', f'LIVEKIT_KEYS={rtc_key}: {rtc_secret}\n'.encode())
    _new('app.env', f'SIVRYN_DATABASE_URL={dsn}\nLIVEKIT_API_KEY={rtc_key}\nLIVEKIT_API_SECRET={rtc_secret}\n'.encode())
    raw = json.dumps(bundle, separators=(',', ':')).encode('utf-8')
    return {'bundle': _standard(raw), 'owner': codes['Host'], 'friend': codes['Friend']}


def initdb(sql):
    with Path('app.env').open('r', encoding='ascii') as f:
        dsn = re.fullmatch(r'SIVRYN_DATABASE_URL=postgres://' r'vkapp:([0-9a-f]{64})@pg:5432/vkdb\n', f.readline())
    if not dsn:
        raise ValueError('Invalid application DSN')
    sql('maintenance',
        f"CREATE ROLE vkapp LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE PASSWORD '{dsn[1]}';\n"
        'CREATE DATABASE vkdb OWNER vkapp;\n')


def _require(ok):
    if not ok:
        raise ValueError('Bootstrap check failed')


def _container(api_base):
    match = re.fullmatch(r'http://([0-9.]+):8080/api/v1', api_base)
    _require(match)
    ip = IPv4Address(match[1])
    _require(any(ip in IPv4Network(net) for net in ('10.0.0.0/8', '172.16.0.0/12', '192.168.0.0/16')))
    return str(ip)


def _request(ip, route, data=None, token=None):
    # Direct connection to the inspected container: no proxy, redirect or retry.
    headers = {'Content-Type': 'application/json'}
    if token:
        headers['Authorization'] = 'Bearer ' + token
    body = None if data is None else json.dumps(data).encode()
    try:
        with closing(http.client.HTTPConnection(ip, 8080, timeout=12)) as conn:
            conn.request('GET' if body is None else 'POST', '/api/v1' + route, body, headers)
            response = conn.getresponse()
            _require(response.status in (200, 201, 204, 403))
            raw = response.read(262145)
            _require(len(raw) <= 262144)
            return response.status, json.loads(raw) if raw else None
    except (http.client.HTTPException, OSError, ValueError):
        # BadStatusLine and decoding errors can carry actual response bytes.
        raise ValueError('Bootstrap API failed') from None


def _channels(views, gid, owner_id, admin):
    view, = views
    _require(view['guild']['id'] == gid and view['guild']['owner_id'] == owner_id)
    _require(bool(view['permissions'] & 1) == admin)  # Permissions::ADMINISTRATOR
    channels = {}
    for channel in view['channels']:
        cid = channel['id']
        _require(channel['guild_id'] == gid and cid and cid not in channels)
        channels[cid] = channel['kind']
    _require({'text', 'voice'} <= set(channels.values()))
    return channels


def accounts(api_base: str, receipt: dict, name: str, sql):
    ip = _container(api_base)

    def api(route, data=None, token=None, expected=200):
        status, result = _request(ip, route, data, token)
        _require(status == expected)
        return result

    def check(statement, expected):
        _require(sql('vkdb', statement) == expected)

    def password(field, role):
        match = re.fullmatch(r'VK1\.' + role + r'\.[A-Za-z0-9_-]{64}\.([A-Za-z0-9_-]{36})', receipt[field])
        _require(match)
        return match[1]

    def register(role, pw, **extra):
        data = dict(username=role, password=pw, **extra)
        status, result = _request(ip, '/auth/register', data)
        if status == 403 and role == 'Denied':
            _require(result['error'] == 'invite_required')
            return
        _require(status == 201)
        token = result['token']
        _require(re.fullmatch(r'[A-Za-z0-9_-]{43}', token))
        sessions.callback(api, '/auth/logout', {}, token, 204)
        _require(role != 'Denied' and result['user']['username'] == role)
        return token, result['user']['id']

    host_pw = password('owner', 'Host')
    friend_pw = password('friend', 'Friend')
    _require(host_pw != friend_pw)
    info = api('/instance')
    _require(info['name'] == name and info['registration'] == 'invite_only')
    check('SELECT count(*) FROM users;', '0')
    with ExitStack() as sessions:
        host, owner_id = register('Host', host_pw)
        check("SELECT is_admin FROM users WHERE username='Host';", 't')
        register('Denied', secrets.token_urlsafe(27))
        guild = api('/guilds', {'name': name, 'text_category': 'Переписка', 'voice_category': 'Разговор'}, host, 201)
        gid = str(UUID(guild['guild']['id']))
        created = _channels([guild], gid, owner_id, True)
        code = api(f'/guilds/{gid}/invites', {}, host)['code']
        _require(re.fullmatch(r'[A-Za-z0-9_-]{10}', code))
        # Return a scalar even with psql -qAt. Never put the invite code in SQL.
        check(f"WITH limited AS (UPDATE invites SET max_uses=1 WHERE guild_id='{gid}' AND uses=0 "
              'RETURNING 1) SELECT count(*) FROM limited;', '1')
        friend, friend_id = register('Friend', friend_pw, invite_code=code)
        _require(owner_id != friend_id and host != friend)
        check("SELECT NOT is_admin FROM users WHERE username='Friend';", 't')
        check(f"SELECT count(*) FROM invites WHERE guild_id='{gid}' AND uses=1 AND max_uses=1;", '1')
        check('SELECT count(*) FROM users;', '2')
        for token, admin in ((host, True), (friend, False)):
            _require(_channels(api('/guilds', token=token), gid, owner_id, admin) == created)
    check('SELECT count(*) FROM sessions;', '0')
