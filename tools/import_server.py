"""Import only PUBLIC, independently verified files from a trusted server owner."""
import argparse
import base64
import hashlib
import ipaddress
import json
from pathlib import Path
import os
import sys
from cryptography import x509
from cryptography.hazmat.primitives import serialization


def bundle(folder):
    def read(name):
        path = folder / name
        if path.is_symlink() or not path.is_file() or path.stat().st_size > 16384:
            raise ValueError()
        return path.read_bytes()

    def public(name, ca):
        raw = read(name)
        cert = x509.load_der_x509_certificate(raw)
        if cert.public_bytes(serialization.Encoding.DER) != raw:
            raise ValueError()
        try:
            is_ca = cert.extensions.get_extension_for_class(x509.BasicConstraints).value.ca
        except x509.ExtensionNotFound:
            is_ca = False
        if is_ca != ca:
            raise ValueError()
        return base64.b64encode(raw).decode('ascii')

    address = read('endpoint').decode('ascii').strip()
    host, port = address.removeprefix('https://').split(':')
    ip = ipaddress.IPv4Address(host)
    if ip.is_multicast or ip.is_unspecified or int(ip) == 0xffffffff or not 1 <= int(port) <= 65535:
        raise ValueError()
    if address != f'https://{ip}:{int(port)}':
        raise ValueError()
    roots = [public(name, True) for name in ('ca.der', 'permanent-ca.der') if (folder/name).exists()]
    if not roots:
        raise ValueError()
    data = dict(endpoint=address, roots=roots)
    for role in ('Host', 'Friend'):
        filename = f'permanent-{role}.der'
        if (folder/filename).exists():
            data[role.lower()] = public(filename, False)
    return json.dumps(data, sort_keys=True, separators=(',', ':')).encode('ascii')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('folder', type=Path)
    parser.add_argument('--install', action='store_true', help='write the approved bundle to APPDATA')
    args = parser.parse_args()
    data = bundle(args.folder)
    pin = hashlib.sha256(data).hexdigest()
    if args.install:
        root = Path(os.environ['APPDATA']) / 'VorkiriServers'
        if not root.is_absolute() or root.resolve().is_relative_to(Path(__file__).resolve().parents[1]):
            raise ValueError()
        root.mkdir(parents=True, exist_ok=True)
        target = root / (pin + '.json')
        if not target.exists():
            with target.open('xb') as f:
                f.write(data)
        if target.is_symlink() or target.read_bytes() != data:
            raise ValueError()
    print(pin)


if __name__ == '__main__':
    try:
        main()
    except (OSError, ValueError, KeyError, x509.DuplicateExtension):
        sys.exit('Server public profile rejected; check the trusted input files and APPDATA.')
