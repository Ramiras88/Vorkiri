"""Local-only mTLS integration. Requires Python cryptography and two libtest EXEs."""
import base64, datetime, hashlib, http.server, ipaddress, json, os, pathlib, ssl, subprocess, sys, tempfile, threading
import socket
from contextlib import ExitStack, contextmanager
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization as ser
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.oid import NameOID, ExtendedKeyUsageOID as Usage


def issue(name, ca=None, usage=None, key=None):
    key = key or ec.generate_private_key(ec.SECP256R1())
    now = datetime.datetime.now(datetime.timezone.utc)
    subject = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, name)])
    builder = (x509.CertificateBuilder().subject_name(subject).public_key(key.public_key())
               .serial_number(x509.random_serial_number()).not_valid_before(now-datetime.timedelta(minutes=1))
               .not_valid_after(now+datetime.timedelta(hours=1)).issuer_name(ca[0].subject if ca else subject)
               .add_extension(x509.BasicConstraints(ca=not ca, path_length=None), True))
    if usage:
        builder = builder.add_extension(x509.ExtendedKeyUsage([usage]), False)
    if usage == Usage.SERVER_AUTH:
        san = x509.SubjectAlternativeName([x509.IPAddress(ipaddress.ip_address('127.0.0.1'))])
        builder = builder.add_extension(san, False)
    return builder.sign(ca[1] if ca else key, hashes.SHA256()), key


def cert(c):
    return base64.b64encode(c[0].public_bytes(ser.Encoding.DER)).decode()


@contextmanager
def home(root, label, hits):
    ca = issue(label)
    client = issue('Host', ca, Usage.CLIENT_AUTH)
    server = issue('loopback', ca, Usage.SERVER_AUTH)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.verify_mode = ssl.CERT_REQUIRED
    ctx.load_verify_locations(cadata=ca[0].public_bytes(ser.Encoding.PEM).decode())
    pem = root / (label + '.pem')
    pem.write_bytes(server[1].private_bytes(ser.Encoding.PEM, ser.PrivateFormat.PKCS8, ser.NoEncryption()) +
                    server[0].public_bytes(ser.Encoding.PEM))
    ctx.load_cert_chain(pem)
    pem.unlink()

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_): pass
        def do_GET(self):
            if self.path != '/probe' or self.connection.getpeercert(binary_form=True) != client[0].public_bytes(ser.Encoding.DER):
                self.send_error(403)
                return
            hits.append(label)
            self.send_response(200)
            self.send_header('Content-Length', str(len(label.encode())))
            self.end_headers()
            self.wfile.write(label.encode())

    with http.server.HTTPServer(('127.0.0.1', 0), Handler) as httpd:
        httpd.socket = ctx.wrap_socket(httpd.socket, server_side=True)
        worker = threading.Thread(target=httpd.serve_forever, daemon=True)
        worker.start()
        try:
            yield dict(endpoint=f'https://127.0.0.1:{httpd.server_port}', roots=[cert(ca)], host=cert(client)), client[1]
        finally:
            httpd.shutdown()
            worker.join(3)


def check_invitation(desktop):
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

    def encoded(data):
        return base64.urlsafe_b64encode(data).rstrip(b'=')

    ca = issue('fixture')
    friend, key = issue('Friend', ca, Usage.CLIENT_AUTH, Ed25519PrivateKey.generate())
    data = json.dumps(dict(endpoint='https://192.0.2.1:18443', roots=[cert(ca)],
                           host=cert(issue('Host', ca, Usage.CLIENT_AUTH)), friend=cert((friend, key)))).encode()
    pin = hashlib.sha256(data).hexdigest()
    material = key.private_bytes(ser.Encoding.DER, ser.PrivateFormat.PKCS8, ser.NoEncryption())
    invitation = b'VK3.' + encoded(data) + b'.VK1.Friend.' + encoded(material) + b'.' + encoded(os.urandom(27))
    with tempfile.TemporaryDirectory() as tmp:
        env = dict(os.environ, APPDATA=tmp, LOCALAPPDATA=tmp, VK_FIXTURE_PIN=pin)
        env.pop('VORKIRI_SERVER', None)
        test = 'ui::server_setup::tests::guest27_public_profile_only_after_continue'
        result = subprocess.run([desktop, '--ignored', '--exact', test, '--test-threads=1'], env=env,
                                input=invitation, capture_output=True, timeout=30)
        if result.returncode or b'1 passed' not in result.stdout:
            raise RuntimeError(f'{test}: failed or did not run (exit {result.returncode})')
        folder = pathlib.Path(tmp) / 'VorkiriServers'
        profile = folder / (pin + '.json')
        assert list(folder.iterdir()) == [profile] and profile.read_bytes() == data
        print('Invitation: paste, invalid replacement, continue, public bytes only, back and local profile OK')


def check(core, desktop):
    check_invitation(desktop)
    hits = []
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        root = pathlib.Path(tmp) / 'VorkiriServers'
        root.mkdir()
        a, ak = stack.enter_context(home(root, 'first', hits))
        b, bk = stack.enter_context(home(root, 'second', hits))

        def run(profile, key, mode, pin=None, app=False):
            data = json.dumps(profile, sort_keys=True).encode()
            identity = pin or hashlib.sha256(data).hexdigest()
            (root / (identity + '.json')).write_bytes(data)
            env = dict(os.environ, APPDATA=tmp, LOCALAPPDATA=tmp, VORKIRI_SERVER=identity, VK_FIXTURE_MODE=mode)
            secret = key.private_bytes(ser.Encoding.DER, ser.PrivateFormat.PKCS8, ser.NoEncryption())
            binary, test = (desktop, 'store::profile25::scoped_restart') if app else (core, 'two_local_homes')
            result = subprocess.run([binary, '--ignored', '--exact', test, '--test-threads=1'], env=env,
                                    input=base64.b64encode(secret) if not app else b'', capture_output=True, timeout=30)
            if result.returncode or b'1 passed' not in result.stdout:
                raise RuntimeError(f'{test} {mode}: failed or did not run (exit {result.returncode})')
            return identity

        pin_a = run(a, ak, 'first')
        env = dict(os.environ, APPDATA=tmp, LOCALAPPDATA=tmp, VK_FIXTURE_PIN=pin_a)
        env.pop('VORKIRI_SERVER', None)
        test = 'ui::server_setup::tests::server25_profile_confirmation'
        result = subprocess.run([desktop, '--ignored', '--exact', test, '--test-threads=1'], env=env,
                                capture_output=True, timeout=30)
        if result.returncode or b'1 passed' not in result.stdout:
            raise RuntimeError(f'{test}: failed or did not run (exit {result.returncode})')
        print('Desktop: preview, back, review and explicit profile activation OK')
        run(b, bk, 'second')
        run(dict(a, roots=b['roots']), ak, 'wrong-root')
        # A failed direct TLS or WebSocket attempt would not appear in HTTP hits.
        # Use a second listener to catch even a bare TCP connection.
        with socket.socket() as trap:
            trap.bind(('127.0.0.1', 0))
            trap.listen()
            run(dict(a, endpoint=f'https://127.0.0.1:{trap.getsockname()[1]}'), ak, 'proxy-denied')
            trap.setblocking(False)
            try:
                client, _ = trap.accept()
            except BlockingIOError:
                print('SOCKS5 rejection: API and Gateway refused, zero direct connections')
            else:
                client.close()
                raise AssertionError('unexpected direct connection')
        run(b, bk, 'invalid', pin_a)
        for change in (dict(endpoint=a['endpoint']+'/'), dict(endpoint='http://127.0.0.1:1'),
                       dict(roots=[]), dict(roots=['AA==']), dict(password='dummy')):
            run(dict(a, **change), ak, 'invalid')
        run(a, ak, 'first')
        for item, mode in [(a, 'first'), (b, 'second'), (dict(a, roots=b['roots']), 'rotated'), (a, 'restore')]:
            run(item, ak, mode, app=True)
        assert hits == ['first','second','first'], 'unexpected request count or destination'
        print('mTLS: A/B/A verified; wrong CA, swapped file and invalid inputs refused; desktop A/B/rotated/A verified')


if __name__ == '__main__':
    if sys.argv[1:] == ['--public-fixture']:
        data = json.dumps(dict(endpoint='https://192.0.2.1:18443', roots=[cert(issue('fixture'))])).encode()
        sys.stdout.buffer.write(hashlib.sha256(data).hexdigest().encode() + data)
    else:
        check(*sys.argv[1:])
