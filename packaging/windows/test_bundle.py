import re
import unittest
from contextlib import redirect_stderr
from io import BytesIO, StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
from zipfile import ZipFile

import bundle as b

SERVER = 'vorkiri-server.tar.gz'
NOTICES = 'Third-Party-Licenses.zip'
DOCUMENTS = ('Packages.tsv', 'LICENSE', 'rtc/ffmpeg/COPYING.LGPLv2.1', 'rtc/openh264/LICENSE',
             'rtc/webrtc/LICENSE', 'rtc/LiveKit/LICENSE.md')


def owner_pins(client, notice, server):
    pins = {**client, 'NOTICE.txt': notice, SERVER: server}
    return {k: pins[k] for k in b.OWNER_FILES if k in pins}


def accepts(rule, installed):
    # Evaluate the generated OR of whole manifests, without running Setup.
    for group in rule.split(' or '):
        checks = []
        for term in group[1:-1].split(' and\n    '):
            absent = re.fullmatch(r"Absent\(Base \+ '([^']+)'\)", term)
            if absent:
                checks.append(absent[1] not in installed)
            else:
                name, digest = re.fullmatch(r"Matches\(Base, '([^']+)', '([a-f0-9]{64})'\)", term).groups()
                checks.append(installed.get(name.replace('\\', '/')) == digest)
        if all(checks):
            return True
    return False


class BundleTest(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.notices = Path(temp.name) / NOTICES
        self.documents = {name: name.encode() for name in DOCUMENTS}
        self.zip = b.archive(self.documents)
        self.notices.write_bytes(self.zip)
        self.old = {name: b.sha(('old ' + name).encode()) for name in b.FILES}
        self.new = {name: b.sha(('new ' + name).encode()) for name in b.FILES}

    def test_edition_cli(self):
        base = ['--tree', 'a' * 40, '--exe', 'app.exe', '--sha256', 'b' * 64, '--deps', 'deps',
                '--work', 'work', '--iscc', 'ISCC.exe', '--compiler-sha256', 'c' * 64]
        client = ['--edition', 'client']
        owner = ['--edition', 'owner']
        archive = ['--server-archive', 'server.tar.gz']
        notices = ['--notices', 'notices.zip', '--notices-sha256', 'f' * 64]
        for edition in [client, owner + archive]:
            for missing in [[], notices[:2], notices[2:]]:
                with self.subTest(edition=edition, options=missing), redirect_stderr(StringIO()):
                    with self.assertRaises(SystemExit):
                        b.arguments(base + edition + ['--fresh-only'] + missing)
        base += notices
        modes = [['--fresh-only'], ['--previous', 'old', 'd' * 64]]
        for mode in modes:
            self.assertIsNone(b.arguments(base + mode + client).server_archive)
            self.assertEqual(b.arguments(base + mode + owner + archive).server_archive, Path(archive[1]))
        extra = ['--previous-owner', 'old-owner', 'e' * 64]
        paired = b.arguments(base + owner + archive + modes[1] + extra)
        self.assertEqual(paired.previous, modes[1][1:])
        self.assertEqual(paired.previous_owner, extra[1:])
        for args in [owner + archive + extra, owner + archive + modes[0] + extra, client + modes[1] + extra,
                     [], client, client + modes[0] + modes[1], modes[0], modes[0] + owner,
                     modes[0] + client + archive, modes[0] + ['--edition', 'other']]:
            with self.subTest(args=args), redirect_stderr(StringIO()), self.assertRaises(SystemExit):
                b.arguments(base + args)

    def test_archive_matches_both_frozen_constants(self):
        path = Path(__file__)
        data = path.read_bytes()
        length = f'const ARCHIVE_LEN: u64 = {len(data)};\n'
        digest = f'const ARCHIVE_SHA: &str = "{b.sha(data)}";\n'
        source = 'apps/desktop/src/provision.rs'
        self.assertEqual(b.server_archive({source: (length + digest).encode()}, path), data)
        for bad in ['', length, digest, length * 2 + digest, length + digest * 2,
                    length.replace(str(len(data)), '1') + digest,
                    length + digest.replace(b.sha(data), '0' * 64),
                    length + digest.replace(b.sha(data), 'invalid')]:
            with self.subTest(source=bad), self.assertRaises(ValueError):
                b.server_archive({source: bad.encode()}, path)

    def test_reject_wrong_notices_even_with_matching_hash(self):
        files = {src: src.encode() for src in b.ASSETS.values()}

        def build(pin):
            b.build_payload(files, b'exe', ['lib v1 | MIT'], 'client', None, None, self.notices, pin)

        with self.assertRaises(ValueError):
            build('0' * 64)
        self.notices.unlink()
        with self.subTest(missing=True), self.assertRaises(ValueError):
            build(b.sha(self.zip))
        unsafe = BytesIO(self.zip)
        with ZipFile(unsafe, 'a') as z:
            z.writestr('../bad', 'x')
        for bad in [b'not a zip', b.archive(files), b.archive(dict(self.documents, LICENSE=b'')),
                    b.archive(dict(self.documents, license=b'alias')), unsafe.getvalue(),
                    *(b.archive({k: v for k, v in self.documents.items() if k != missing}) for missing in DOCUMENTS)]:
            self.notices.write_bytes(bad)
            with self.subTest(digest=b.sha(bad)), self.assertRaises(ValueError):
                build(b.sha(bad))

    def test_exact_manifest(self):
        self.assertEqual(b.parse(b.manifest(self.old)), self.old)
        for bad in [{}, dict(self.old, extra='0' * 64), dict(self.old, LICENSE='invalid'),
                    {k: v for k, v in self.old.items() if k != 'Source.zip'}]:
            with self.subTest(entries=len(bad)), self.assertRaises(ValueError):
                b.parse(b.manifest(bad))
        with self.assertRaises(ValueError):
            b.parse(b.manifest(self.old) * 2)

    def test_previous_pin(self):
        data = b.manifest(self.old)
        self.assertEqual(b.previous(data, b.sha(data)), self.old)
        with self.assertRaises(ValueError):
            b.previous(data + b'\n', b.sha(data))

    def test_previous_owner_pin(self):
        owner = {**self.old, 'NOTICE.txt': b.sha(b'old owner'), SERVER: b.sha(b'archive')}
        data = b.manifest(owner)
        self.assertEqual(b.previous(data, b.sha(data), owner=True), owner)
        with self.assertRaises(ValueError):
            b.previous(data + b'\n', b.sha(data), owner=True)
        plain = b.manifest(self.old)
        with self.assertRaises(ValueError):
            b.previous(plain, b.sha(plain), owner=True)

    def test_approved_releases_are_whole_sets(self):
        rule = b.rule([self.old, self.new])
        self.assertEqual(rule.count(' or '), 1)
        for term, release in zip(rule.split(' or '), [self.old, self.new], strict=True):
            for name, digest in release.items():
                self.assertIn(name.replace('/', '\\'), term)
                self.assertIn(digest, term)

    def test_exact_owner_manifest_and_stray_archive(self):
        owner = {**self.new, 'NOTICE.txt': b.sha(b'owner'), SERVER: b.sha(b'archive')}
        client_rule = b.rule([self.new, self.old])
        self.assertFalse(accepts(client_rule, {**self.new, SERVER: owner[SERVER]}))
        self.assertEqual(b.parse(b.manifest(owner), owner=True), owner)
        for name in owner:
            with self.subTest(missing=name), self.assertRaises(ValueError):
                b.parse(b.manifest({k: v for k, v in owner.items() if k != name}), owner=True)
        data = b.manifest(owner)
        with self.assertRaises(ValueError):
            b.previous(data, b.sha(data))
        owner_rule = b.rule([owner, self.new, self.old])
        for plain in [self.new, self.old]:
            for rule in [client_rule, owner_rule]:
                self.assertTrue(accepts(rule, plain))
                self.assertFalse(accepts(rule, {**plain, SERVER: owner[SERVER]}))
                self.assertFalse(accepts(rule, {**plain, SERVER: 'stray'}))
                self.assertFalse(accepts(rule, {**self.old, 'Vorkiri.exe': self.new['Vorkiri.exe']}))
        self.assertTrue(accepts(owner_rule, owner))
        self.assertFalse(accepts(client_rule, owner))
        for rule in [client_rule, owner_rule]:
            self.assertFalse(accepts(rule, {**owner, SERVER: b.sha(b'changed')}))
            self.assertFalse(accepts(rule, {k: v for k, v in owner.items() if k != SERVER}))

    def test_payload_and_upgrade_matrix(self):
        path = Path(__file__)
        blob = path.read_bytes()
        files = {src: src.encode() for src in b.ASSETS.values()}
        files['apps/desktop/src/provision.rs'] = (
            f'const ARCHIVE_LEN: u64 = {len(blob)};\nconst ARCHIVE_SHA: &str = "{b.sha(blob)}";\n').encode()
        for old in [None, self.old]:
            common = (files, b'client exe', ['lib v1 | MIT'])
            notices = (self.notices, b.sha(self.zip))
            client, plain = b.build_payload(*common, 'client', None, old, *notices)
            owner, full = b.build_payload(*common, 'owner', path, old, *notices)
            self.assertEqual(len(b.FILES), 10)
            self.assertEqual(tuple(client), b.FILES)
            self.assertEqual(tuple(owner), b.OWNER_FILES)
            self.assertEqual(tuple(client)[9:], (NOTICES,))
            self.assertEqual(tuple(owner)[9:], (SERVER, NOTICES))
            self.assertEqual(client[NOTICES], self.zip)
            self.assertEqual(client['Source.zip'], b.archive(files))
            self.assertEqual(owner[SERVER], blob)
            self.assertEqual([k for k in client if client[k] != owner[k]], ['NOTICE.txt'])
            for payload, releases in [(client, plain), (owner, full)]:
                self.assertIn(files['NOTICE.md'], payload['NOTICE.txt'])
                self.assertEqual(releases[0], {k: b.sha(v) for k, v in payload.items()})
                self.assertEqual(accepts(b.rule(releases), self.old), old is not None)
                self.assertTrue(accepts(b.rule(releases), plain[0]))
                self.assertEqual(accepts(b.rule(releases), full[0]), payload is owner)
                stripped = {k: v for k, v in full[0].items() if k != SERVER}
                self.assertFalse(accepts(b.rule(releases), stripped))
            with self.assertRaises(ValueError):
                b.build_payload(*common, 'client', None, stripped, *notices)

    def test_beta30_to_31_notices_and_editions(self):
        files = {'packaging/windows/Vorkiri.iss': b'@EDITION@ @VERSION@ @FILES@\nResult := @ACCEPT@'}
        old = {k: v for k, v in self.old.items() if k != NOTICES}
        old_owner = owner_pins(old, b.sha(b'owner30'), b.sha(b'archive'))
        owner = owner_pins(self.new, b.sha(b'owner31'), b.sha(b'archive'))
        for pins in (old, old_owner):
            data = b.manifest(pins)
            with self.assertRaises(ValueError):
                b.parse(data, owner=SERVER in pins)
            self.assertEqual(b.previous(data, b.sha(data), owner=SERVER in pins), pins)
        for edition, releases, prior in [('client', [self.new, old], None),
                                         ('owner', [owner, self.new, old], old_owner)]:
            rule = b.render(files, '0.1.0.31', edition, releases, prior).split('Result := ')[1]
            for pins in [old, old_owner, self.new, owner]:
                with self.subTest(edition=edition, files=len(pins), owner=SERVER in pins):
                    self.assertEqual(accepts(rule, pins), SERVER not in pins or edition == 'owner')
                    if SERVER in pins:
                        self.assertFalse(accepts(rule, {k: v for k, v in pins.items() if k != SERVER}))
                    if NOTICES in pins:
                        self.assertFalse(accepts(rule, {k: v for k, v in pins.items() if k != NOTICES}))
                        self.assertFalse(accepts(rule, {**pins, NOTICES: pins['Source.zip']}))
                    else:
                        self.assertFalse(accepts(rule, {**pins, NOTICES: self.new[NOTICES]}))
        with self.assertRaises(ValueError):
            b.render(files, '0.1.0.31', 'owner', [owner, self.new, old], {**old_owner, NOTICES: self.new[NOTICES]})

    def test_previous_owner_upgrade_matrix(self):
        files = {'packaging/windows/Vorkiri.iss': b'@EDITION@ @VERSION@ @FILES@\nResult := @ACCEPT@'}
        archive = b.sha(b'unchanged archive')
        owner = owner_pins(self.new, b.sha(b'owner'), archive)
        old_owner = {**self.old, 'NOTICE.txt': owner['NOTICE.txt'], SERVER: archive}
        releases = [owner, self.new, self.old]
        client = b.render(files, '0.1.0.28', 'client', releases[1:])
        unpaired = b.render(files, '0.1.0.28', 'owner', releases)
        paired = b.render(files, '0.1.0.28', 'owner', releases, old_owner)
        for script, allowed in [(client, False), (unpaired, False), (paired, True)]:
            rule = script.split('Result := ')[1]
            self.assertTrue(accepts(rule, self.old))
            self.assertEqual(accepts(rule, old_owner), allowed)
            self.assertFalse(accepts(rule, {**self.old, SERVER: archive}))
            for name in old_owner:
                with self.subTest(name=name):
                    self.assertFalse(accepts(rule, {k: v for k, v in old_owner.items() if k != name}))
                    self.assertFalse(accepts(rule, {**old_owner, name: b.sha(b'changed')}))
                    if old_owner[name] != owner[name]:
                        self.assertFalse(accepts(rule, {**old_owner, name: owner[name]}))
        for edition, base in [('client', releases[1:]), ('owner', releases[:2])]:
            with self.assertRaises(ValueError):
                b.render(files, '0.1.0.28', edition, base, old_owner)
        for bad in [{**self.old, SERVER: archive}, {**old_owner, 'Source.zip': self.new['Source.zip']},
                    {k: v for k, v in old_owner.items() if k != SERVER}]:
            with self.assertRaises(ValueError):
                b.render(files, '0.1.0.28', 'owner', releases, bad)

    def test_render_uses_frozen_script_and_both_releases(self):
        files = {'packaging/windows/Vorkiri.iss': b'frozen @EDITION@ @VERSION@ @FILES@ @ACCEPT@'}
        script = b.render(files, '0.1.0.27', 'client', [self.new, self.old])
        self.assertTrue(script.startswith('frozen Client 0.1.0.27 Source: "item0.bin"'))
        self.assertIn(self.new['Source.zip'], script)
        self.assertIn(self.old['Source.zip'], script)
        with self.assertRaises(ValueError):
            b.render({}, '0.1.0.27', 'client', [self.new])

    def test_setup_files_and_output_names_by_edition(self):
        files = {'packaging/windows/Vorkiri.iss': (b.HERE / 'Vorkiri.iss').read_bytes()}
        owner = owner_pins(self.new, b.sha(b'owner'), b.sha(b'archive'))
        for label, releases in [('Client', [self.new, self.old]), ('Owner', [owner, self.new, self.old])]:
            script = b.render(files, '0.1.0.27', label.lower(), releases)
            self.assertIn(f'OutputBaseFilename=Vorkiri-{label}-0.1.0.27-x64-Setup\n', script)
            self.assertIn(f'OutputBaseFilename=Smoke-{label}-0.1.0.27\n', script)
            self.assertIn('AppId=Vorkiri25.Desktop\n', script)
            self.assertIn(r'DefaultDirName={localappdata}\Programs\Vorkiri Beta', script)
            self.assertIn('DLLGetLastError = 2', script)
            self.assertIn('VPS', script)
            lines = [line for line in script.splitlines() if line.startswith('Source:')]
            self.assertEqual(len(lines), len(releases[0]))
            for i, (name, line) in enumerate(zip(releases[0], lines, strict=True)):
                self.assertIn(f'"item{i}.bin"', line)
                self.assertIn(f'DestName: "{Path(name).name}"', line)
            self.assertEqual(SERVER in '\n'.join(lines), label == 'Owner')
            self.assertEqual(owner[SERVER] in script, label == 'Owner')
        for edition, releases in [('client', [owner]), ('client', [self.new, owner]), ('owner', [self.new])]:
            with self.assertRaises(ValueError):
                b.render(files, '0.1.0.27', edition, releases)

    def test_smoke_is_separate(self):
        script = (b.HERE / 'Vorkiri.iss').read_text(encoding='utf-8-sig')
        smoke, normal = script.split('#ifdef IsolatedSmoke', 1)[1].split('#endif', 1)[0].split('#else')
        self.assertIn('CreateUninstallRegKey=no', smoke)
        self.assertIn(r'DefaultDirName={src}\Тест установки', smoke)
        self.assertNotIn('AppMutex=', smoke)
        self.assertIn(r'AppMutex=Local\Vorkiri25.Desktop.Instance', normal)
        self.assertIn('#ifndef IsolatedSmoke\n[Icons]', script)
        self.assertNotIn('[Run]', script)
        self.assertNotIn('[UninstallDelete]', script)

    def test_dependencies_have_no_build_paths(self):
        line = 'test v1.2.3 (X:/dev/test) | MIT OR Apache-2.0'
        self.assertEqual(b.dependencies(line + '\n' + line + ' (*)'), ['test v1.2.3 | MIT OR Apache-2.0'])
        for bad in ['', 'unknown format', 'test v1.0 | X:/dev/test']:
            with self.assertRaises(ValueError):
                b.dependencies(bad)

    def test_archive_has_exact_content(self):
        files = {'Cargo.toml': b'ok', 'vendor/test.rs': b'\x00\x01'}
        with ZipFile(BytesIO(b.archive(files))) as z:
            self.assertEqual({k: z.read(k) for k in z.namelist()}, files)
        for bad in ['../bad', 'bad\\name', '/root', 'x:stream', 'folder//bad']:
            with self.assertRaises(ValueError):
                b.archive({bad: b'x'})
