import unittest
from io import BytesIO
from zipfile import ZipFile

import bundle as b


class BundleTest(unittest.TestCase):
    def setUp(self):
        self.old = {name: b.sha(('old ' + name).encode()) for name in b.FILES}
        self.new = {name: b.sha(('new ' + name).encode()) for name in b.FILES}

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

    def test_approved_releases_are_whole_sets(self):
        rule = b.rule([self.old, self.new])
        self.assertEqual(rule.count(' or '), 1)
        for term, release in zip(rule.split(' or '), [self.old, self.new], strict=True):
            for name, digest in release.items():
                self.assertIn(name.replace('/', '\\'), term)
                self.assertIn(digest, term)

    def test_render_uses_frozen_script_and_both_releases(self):
        files = {'packaging/windows/Vorkiri.iss': b'frozen @VERSION@ @FILES@ @ACCEPT@'}
        script = b.render(files, '0.1.0.26', ['first', 'second'], [self.new, self.old])
        self.assertTrue(script.startswith('frozen 0.1.0.26 first\nsecond '))
        self.assertIn(self.new['Source.zip'], script)
        self.assertIn(self.old['Source.zip'], script)
        with self.assertRaises(ValueError):
            b.render({}, '0.1.0.26', [], [self.new])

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
