"""Offline contract tests. No files, database, or network connections."""
import base64
import contextlib
import io
import json
import re
import unittest
from datetime import datetime, timezone
from ipaddress import IPv4Address
from pathlib import Path
from unittest.mock import patch

from cryptography import x509
from cryptography.hazmat.primitives import serialization as ser
from cryptography.hazmat.primitives.asymmetric import ec, ed25519
from cryptography.x509.oid import ExtendedKeyUsageOID as Usage

import bootstrap

IP = '192.0.2.1'


def standard(value):
    data = base64.b64decode(value, validate=True)
    if base64.b64encode(data).decode() != value:
        raise ValueError('noncanonical Base64')
    return data


def public(key):
    return key.public_key().public_bytes(ser.Encoding.DER, ser.PublicFormat.SubjectPublicKeyInfo)


class Preparation(unittest.TestCase):
    def setUp(self):
        self.files = {}
        self.mkdir = self.enterContext(patch.object(Path, 'mkdir', autospec=True))
        self.enterContext(patch.object(Path, 'open', autospec=True, side_effect=self.open_file))
        self.out = self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.err = self.enterContext(contextlib.redirect_stderr(io.StringIO()))

    def tearDown(self):
        self.assertFalse(self.out.getvalue() or self.err.getvalue())

    @contextlib.contextmanager
    def open_file(self, path, mode='r', **kwargs):
        name = path.as_posix()
        if mode == 'r':
            yield io.StringIO(self.files[name].decode('ascii'))
            return
        self.assertEqual(mode, 'xb')
        if name in self.files:
            raise FileExistsError
        buf = io.BytesIO()
        yield buf
        self.files[name] = buf.getvalue()

    def test_env_and_initdb(self):
        bootstrap.prepare(IP)
        app = dict(line.split('=', 1) for line in self.files['app.env'].decode().splitlines())
        self.assertEqual(set(app), {'SIVRYN_DATABASE_URL', 'LIVEKIT_API_KEY', 'LIVEKIT_API_SECRET'})
        key, secret = app['LIVEKIT_API_KEY'], app['LIVEKIT_API_SECRET']
        self.assertTrue(self.files['rtc.env'] == f'LIVEKIT_KEYS={key}: {secret}\n'.encode())
        self.assertTrue(re.fullmatch('[a-f0-9]{24}', key) and re.fullmatch('[a-f0-9]{64}', secret))
        pg = re.fullmatch(rb'POSTGRES_USER=vkowner\nPOSTGRES_DB=maintenance\nPOSTGRES_PASSWORD=([0-9a-f]{64})\n',
                          self.files['pg.env'])
        self.assertTrue(pg is not None)
        dsn = re.fullmatch(r'postgres://' r'vkapp:([0-9a-f]{64})@pg:5432/vkdb', app['SIVRYN_DATABASE_URL'])
        self.assertTrue(dsn is not None)
        pw = dsn[1]
        self.assertEqual(len({pw, pg[1].decode(), secret}), 3)
        statements = []
        bootstrap.initdb(lambda db, query: statements.append((db, query)))
        self.assertTrue(statements == [('maintenance',
            f"CREATE ROLE vkapp LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE PASSWORD '{pw}';\n"
            'CREATE DATABASE vkdb OWNER vkapp;\n')])
        self.files['app.env'] = self.files['app.env'].replace(pw.encode(), b"'" * 64)
        with self.assertRaises(ValueError):
            bootstrap.initdb(lambda *_: self.fail('unexpected SQL'))

    def test_receipt_and_private_files(self):
        receipt = bootstrap.prepare(IP)
        self.assertEqual(set(receipt), {'bundle', 'owner', 'friend'})
        raw = standard(receipt['bundle'])
        bundle = json.loads(raw.decode('utf-8'))
        self.assertEqual(set(bundle), {'endpoint', 'roots', 'host', 'friend'})
        self.assertEqual(bundle['endpoint'], 'https://192.0.2.1:18443')
        self.assertEqual(len(bundle['roots']), 1)
        self.assertEqual(set(self.files), {'cert/ca.pem', 'cert/server.pem', 'cert/server.key',
                                           'app.env', 'pg.env', 'rtc.env'})
        self.mkdir.assert_called_once_with(Path('cert'), mode=0o700)
        ca = x509.load_der_x509_certificate(standard(bundle['roots'][0]))
        self.assertTrue(ca.public_bytes(ser.Encoding.PEM) == self.files['cert/ca.pem'])
        server = x509.load_pem_x509_certificate(self.files['cert/server.pem'])
        server_key = ser.load_pem_private_key(self.files['cert/server.key'], None)
        self.assertTrue(public(server) == public(server_key))
        san = server.extensions.get_extension_for_class(x509.SubjectAlternativeName).value
        self.assertEqual(san.get_values_for_type(x509.IPAddress), [IPv4Address(IP)])
        credentials = []
        certs = [(ca, None), (server, Usage.SERVER_AUTH)]
        for field, role in [('owner', 'Host'), ('friend', 'Friend')]:
            code = receipt[field]
            self.assertTrue(re.fullmatch(r'VK1\.' + role + r'\.[\w-]{64}\.[\w-]{36}', code, re.ASCII))
            _, _, encoded, pw = code.split('.')
            der = base64.urlsafe_b64decode(encoded)
            self.assertEqual(len(der), 48)
            self.assertEqual(len(base64.urlsafe_b64decode(pw)), 27)
            key = ser.load_der_private_key(der, None)
            self.assertIsInstance(key, ed25519.Ed25519PrivateKey)
            cert = x509.load_der_x509_certificate(standard(bundle[role.lower()]))
            self.assertTrue(public(cert) == public(key))
            certs.append((cert, Usage.CLIENT_AUTH))
            credentials.append((encoded, pw))
            for secret in (encoded.encode(), pw.encode(), der[-32:]):
                self.assertFalse(any(secret in data for data in [raw, *self.files.values()]))
        self.assertTrue(all(a != b for a, b in zip(*credentials)))
        self.assertEqual(len({public(cert) for cert, _ in certs}), 4)
        for cert, usage in certs:
            self.assertEqual(cert.issuer, ca.subject)
            ca.public_key().verify(cert.signature, cert.tbs_certificate_bytes, ec.ECDSA(cert.signature_hash_algorithm))
            self.assertEqual(cert.extensions.get_extension_for_class(x509.BasicConstraints).value.ca, usage is None)
            if usage:
                self.assertEqual(list(cert.extensions.get_extension_for_class(x509.ExtendedKeyUsage).value), [usage])
            now = datetime.now(timezone.utc)
            if hasattr(cert, 'not_valid_before_utc'):
                self.assertTrue(cert.not_valid_before_utc <= now < cert.not_valid_after_utc)
            else:
                self.assertTrue(cert.not_valid_before <= now.replace(tzinfo=None) < cert.not_valid_after)
        before = self.files.copy()
        with self.assertRaises(FileExistsError):
            bootstrap.prepare(IP)
        self.assertTrue(before == self.files)

    def test_bad_address_before_writes(self):
        for value in ('0.0.0.0', '224.0.0.1', '255.255.255.255', '::1', 'host.invalid'):
            with self.assertRaises(ValueError):
                bootstrap.prepare(value)
        self.assertFalse(self.files)
        self.mkdir.assert_not_called()


class Accounts(unittest.TestCase):
    base = 'http://172.19.0.3:8080/api/v1'
    name = 'Комната'
    gid = '00000000-0000-7000-8000-000000000001'

    def setUp(self):
        self.receipt = {'owner': 'VK1.Host.' + 'A'*64 + '.' + '_-'*18,
                        'friend': 'VK1.Friend.' + 'B'*64 + '.' + '-_'*18}
        self.host = {'user': {'username': 'Host', 'id': 'h'}, 'token': 'H'*43}
        self.friend = {'user': {'username': 'Friend', 'id': 'f'}, 'token': 'F'*43}
        self.view = {'guild': {'id': self.gid, 'owner_id': 'h'}, 'permissions': 1,
                     'channels': [{'id': kind, 'kind': kind, 'guild_id': self.gid} for kind in ('text', 'voice')]}
        self.guest = dict(self.view, permissions=1024)
        self.info = {'name': self.name, 'registration': 'invite_only'}
        self.denied = (403, {'error': 'invite_required'})
        self.status = 204
        self.requests = []
        self.queries = []
        self.http = self.enterContext(patch('http.client.HTTPConnection'))
        conn = self.http.return_value
        conn.request.side_effect = self.request
        self.response = conn.getresponse.return_value
        self.out = self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.err = self.enterContext(contextlib.redirect_stderr(io.StringIO()))

    def tearDown(self):
        self.assertFalse(self.out.getvalue() or self.err.getvalue())

    def request(self, method, path, body, headers):
        data = json.loads(body) if body else None
        role = {None: None, 'Bearer ' + 'H'*43: 'Host', 'Bearer ' + 'F'*43: 'Friend'}.get(
            headers.get('Authorization'), 'unknown')
        self.requests.append((method, path, role, data))
        route = path.removeprefix('/api/v1')
        if route == '/instance':
            status, value = 200, self.info
        elif route == '/auth/register':
            status, value = {'Host': (201, self.host), 'Friend': (201, self.friend)}.get(data['username'], self.denied)
        elif route == '/guilds' and method == 'POST':
            status, value = 201, self.view
        elif route == '/guilds':
            status, value = 200, [self.view if role == 'Host' else self.guest]
        elif route == f'/guilds/{self.gid}/invites':
            status, value = 200, {'code': 'samplecode'}
        elif route == '/auth/logout':
            status, value = self.status if role == 'Friend' else 204, None
        else:
            self.fail('unexpected route')
        self.response.status = status
        self.response.read.return_value = json.dumps(value).encode() if value is not None else b''

    def sql(self, db, query):
        self.assertEqual(db, 'vkdb')
        self.queries.append(query)
        if 'is_admin' in query:
            return 't'
        if 'invites' in query:
            return '1'
        if 'sessions' in query:
            return '0'
        if 'FROM users' in query:
            return '0' if not any(r[1].endswith('/register') for r in self.requests) else '2'
        self.fail('unexpected SQL')

    def run_setup(self):
        return bootstrap.accounts(self.base, self.receipt, self.name, self.sql)

    def logouts(self):
        return [r[2] for r in self.requests if r[1] == '/api/v1/auth/logout']

    def test_one_use_invite(self):
        self.assertIsNone(self.run_setup())
        self.assertTrue(all(c.args == ('172.19.0.3', 8080) for c in self.http.call_args_list))
        self.assertEqual([(m, p, role) for m, p, role, _ in self.requests], [
            ('GET', '/api/v1/instance', None), ('POST', '/api/v1/auth/register', None),
            ('POST', '/api/v1/auth/register', None), ('POST', '/api/v1/guilds', 'Host'),
            ('POST', f'/api/v1/guilds/{self.gid}/invites', 'Host'), ('POST', '/api/v1/auth/register', None),
            ('GET', '/api/v1/guilds', 'Host'), ('GET', '/api/v1/guilds', 'Friend'),
            ('POST', '/api/v1/auth/logout', 'Friend'), ('POST', '/api/v1/auth/logout', 'Host')])
        self.assertTrue(self.requests[1][3] == {'username': 'Host', 'password': '_-'*18})
        self.assertTrue(set(self.requests[2][3]) == {'username', 'password'})
        self.assertTrue(self.requests[3][3]['name'] == self.name)
        self.assertTrue(self.requests[5][3] == {'username': 'Friend', 'password': '-_'*18, 'invite_code': 'samplecode'})
        checks = '\n'.join(self.queries)
        for expected in ('SELECT is_admin', 'SELECT NOT is_admin', 'UPDATE invites SET max_uses=1',
                         'uses=1 AND max_uses=1', 'FROM sessions'):
            self.assertTrue(expected in checks)

    def test_refuse_open_instance(self):
        self.info['registration'] = 'open'
        with self.assertRaises(ValueError):
            self.run_setup()
        self.assertEqual(len(self.requests), 1)

    def test_denial_must_be_invite_required(self):
        self.denied = 403, {'error': 'forbidden'}
        with self.assertRaises(ValueError):
            self.run_setup()
        self.assertEqual(self.logouts(), ['Host'])

    def test_no_redirect(self):
        self.denied = 307, {'error': 'private response'}
        with self.assertRaises(ValueError) as error:
            self.run_setup()
        self.assertFalse('private response' in str(error.exception))
        self.assertEqual(len(self.requests), 4)
        self.assertEqual(self.logouts(), ['Host'])

    def test_protocol_error_redacted(self):
        from http.client import BadStatusLine
        self.http.return_value.getresponse.side_effect = BadStatusLine('untrusted status')
        with self.assertRaises(ValueError) as error:
            self.run_setup()
        self.assertFalse('untrusted status' in str(error.exception))

    def test_no_external_destination(self):
        for host in ('example.invalid', '127.0.0.1', '8.8.8.8', '172.19.0.3@other', '172.19.0.3/path'):
            self.base = f'http://{host}:8080/api/v1'
            with self.assertRaises(ValueError):
                self.run_setup()
        self.http.assert_not_called()

    def test_mismatched_voice_logs_both_out(self):
        self.guest['channels'] = [self.view['channels'][0], dict(self.view['channels'][1], id='other')]
        with self.assertRaises(ValueError):
            self.run_setup()
        self.assertEqual(self.logouts(), ['Friend', 'Host'])

    def test_logout_failure_still_logs_other_out(self):
        self.status = 500
        with self.assertRaises(ValueError):
            self.run_setup()
        self.assertEqual(self.logouts(), ['Friend', 'Host'])


if __name__ == '__main__':
    unittest.main()
