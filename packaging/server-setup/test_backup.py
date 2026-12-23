"""Offline only: python3 -IB test_backup.py (no Docker daemon or credentials)."""
from contextlib import nullcontext, redirect_stdout, redirect_stderr
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest import mock

SPEC = importlib.util.spec_from_file_location('backup', Path(__file__).with_name('backup.py'))
b = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(b)

INSTALL = 'ab' * 16
GENERATION = '0123456789abcdef' * 2
CID = 'c' * 64
KEY = 'abcdefff' + 'a' * 24
COPY = (b'-- PostgreSQL database dump\nSET statement_timeout = 0;\n'
        b'COPY public.files (id, uploader_id, size, content_type) FROM stdin;\n'
        b'abcdefff-aaaa-aaaa-aaaa-aaaaaaaaaaaa\t\\N\t4\tapplication/octet-stream\n'
        b'\\.\n-- PostgreSQL database dump complete\n')


class ArchiveRows(unittest.TestCase):
    def test_only_rows_from_dump(self):
        self.assertEqual(b.rows(COPY), {KEY: 4})
        row = COPY.splitlines(keepends=True)[3]
        self.assertEqual(b.rows(COPY.replace(row, b'')), {})
        for bad in (b'', COPY * 2, COPY.replace(row, row * 2), COPY.replace(b'\\.', b''),
                    COPY.replace(b'abcdefff', b'../files'), COPY.replace(b'\t4\t', b'\t-1\t')):
            with self.assertRaises(ValueError):
                b.rows(bad)


class Sandbox(unittest.TestCase):
    def setUp(self):
        scratch = os.environ.get('TMPDIR')
        if os.name == 'nt' and (not scratch or Path(scratch).drive.upper() != 'D:'):
            self.fail('Set TMPDIR to a local scratch directory on D:')
        tmp = tempfile.TemporaryDirectory(dir=scratch)
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.volumes = self.root / 'volumes'
        self.idfile = self.root / 'install.id'
        self.idfile.write_bytes(INSTALL.encode() + b'\n')
        self.idfile.chmod(0o600)
        self.env = self.root / '.env'
        self.objects = {}
        self.select_volumes()
        self.enterContext(mock.patch.multiple(b, ROOT=self.root, VOLUMES=self.volumes))
        self.inspect = self.enterContext(mock.patch.object(b, 'inspect',
            side_effect=lambda kind, name: self.objects[name]))

    def select_volumes(self, generation=None):
        suffix = '_' + generation if generation else ''
        self.env.write_text(f'VK_DB_VOLUME="vorkiri_db{suffix}"\nVK_FILES_VOLUME="vorkiri_files{suffix}"\n'
                            'VK_NAME="Тест"\n', encoding='utf8')
        self.env.chmod(0o600)
        for short, svc, dest in [('db', 'pg', '/var/lib/postgresql'), ('files', 'api', '/data/files')]:
            name = 'vorkiri_' + short + suffix
            data = self.volumes / name / '_data'
            data.mkdir(parents=True)
            self.objects[name] = dict(Name=name, Driver='local', Scope='local', Options=None,
                                      Mountpoint=str(data), Labels={'io.vorkiri.install': INSTALL})
            if generation:
                self.objects[name]['Labels']['io.vorkiri.generation'] = generation
            container = 'vorkiri-' + svc + '-1'
            self.objects[container] = dict(Name='/' + container, Id=CID if svc == 'pg' else 'd' * 64,
                Running=True, Labels={'io.vorkiri.install': INSTALL, 'com.docker.compose.project': 'vorkiri',
                                      'com.docker.compose.service': svc},
                Mounts=[dict(Type='volume', Name=name, Source=str(data), Destination=dest)])
        self.src = data
        self.blob = data / KEY[:2] / KEY
        self.blob.parent.mkdir()
        self.blob.write_bytes(b'data')


class Ownership(Sandbox):
    def test_select_rotated_pair_with_original_volumes_retained(self):
        self.select_volumes(GENERATION)
        self.assertEqual(b.source(INSTALL), (CID, self.src))
        self.assertEqual(b.volume_names(INSTALL), ('vorkiri_db_' + GENERATION, 'vorkiri_files_' + GENERATION))

    def test_require_private_env_before_inspect(self):
        link = self.root / 'linked.env'
        os.link(self.env, link)
        with self.assertRaises(ValueError):
            b.source(INSTALL)
        self.env.unlink()
        with self.assertRaises(FileNotFoundError):
            b.source(INSTALL)
        self.inspect.assert_not_called()

    def test_reject_incomplete_or_ambiguous_volume_assignments(self):
        db = 'VK_DB_VOLUME="vorkiri_db"\n'
        files = 'VK_FILES_VOLUME="vorkiri_files"\n'
        valid = db + files
        for text in ('', db, files, db + valid, valid + files, valid.replace('"', "'"),
                     valid.replace('"', ''), valid + ' ' + db, valid + files.replace('=', ' = '),
                     valid + 'export ' + db, valid + 'VK_FILES_VOLUME=elsewhere\n',
                     valid + 'VK_DB_VOLUME\t= "vorkiri_db"\n', valid + 'VK_FILES_VOLUME="vorkiri_files" # extra\n'):
            with self.subTest(text=text), self.assertRaises(ValueError):
                self.env.write_text(text, encoding='utf8')
                b.volume_names(INSTALL)

    def test_reject_mixed_or_invalid_volume_names(self):
        suffix = '_' + GENERATION
        for left, right in [('', suffix), (suffix, ''), (suffix, '_' + 'f' * 32),
                            (suffix.upper(), suffix.upper()), (suffix[:-1], suffix[:-1]),
                            (suffix + '0', suffix + '0'), ('_other', '_other'), ('/path', '/path')]:
            with self.subTest(left=left, right=right), self.assertRaises(ValueError):
                self.env.write_text(f'VK_DB_VOLUME="vorkiri_db{left}"\nVK_FILES_VOLUME="vorkiri_files{right}"\n',
                                    encoding='utf8')
                b.volume_names(INSTALL)

    def test_require_generation_and_install_on_both_rotated_volumes(self):
        self.select_volumes(GENERATION)
        for short in ('db', 'files'):
            labels = self.objects['vorkiri_' + short + '_' + GENERATION]['Labels']
            for key in ('io.vorkiri.generation', 'io.vorkiri.install'):
                with self.subTest(short=short, key=key), mock.patch.dict(labels):
                    del labels[key]
                    with self.assertRaises(ValueError):
                        b.source(INSTALL)
                    labels[key] = 'f' * 32
                    with self.assertRaises(ValueError):
                        b.source(INSTALL)

    def test_reject_missing_api_install_label(self):
        del self.objects['vorkiri-api-1']['Labels']['io.vorkiri.install']
        with self.assertRaises(ValueError):
            b.source(INSTALL)

    def test_require_exact_install_and_mounts(self):
        self.assertEqual(b.identity(), INSTALL)
        self.assertEqual(b.volume_names(INSTALL), ('vorkiri_db', 'vorkiri_files'))
        self.assertEqual(b.source(INSTALL), (CID, self.src))
        for name in ('vorkiri_db', 'vorkiri_files', 'vorkiri-pg-1'):
            with mock.patch.dict(self.objects[name]['Labels'], {'io.vorkiri.install': '0' * 32}):
                with self.assertRaises(ValueError):
                    b.source(INSTALL)
        with mock.patch.dict(self.objects['vorkiri-api-1']['Labels'], {b.LABEL: 'f' * 32}):
            with self.assertRaises(ValueError):
                b.source(INSTALL)
        for svc in ('pg', 'api'):
            obj = self.objects['vorkiri-' + svc + '-1']
            with mock.patch.dict(obj['Mounts'][0], Name='another'):
                with self.assertRaises(ValueError):
                    b.source(INSTALL)
        for value in (INSTALL.upper(), ' ' + INSTALL, INSTALL + '\n\n', INSTALL[:-1]):
            self.idfile.write_bytes(value.encode())
            with self.assertRaises(ValueError):
                b.identity()


class Workflow(Sandbox):
    def setUp(self):
        super().setUp()
        self.store = self.root / 'backups'
        self.dump = b'PGDMP' + b'x' * 1024
        self.cmd = self.enterContext(mock.patch.object(b.sp, 'Popen', side_effect=self.fake_pg))

    def fake_pg(self, args, **kw):
        self.assertIn(CID, args)
        self.assertEqual(kw['stderr'], b.sp.DEVNULL)
        if 'pg_dump' in args:
            self.assertIn('-Fc', args)
            self.assertIn('vkapp', args)
            self.assertIn('vkdb', args)
            data = self.dump
        else:
            self.assertIn('pg_restore', args)
            self.assertNotIn('-d', args)
            # Popen inherits the underlying descriptor, not Python's buffered reader.
            self.assertEqual(os.lseek(kw['stdin'].fileno(), 0, os.SEEK_CUR), 0)
            self.assertEqual(os.read(kw['stdin'].fileno(), len(self.dump) + 1), self.dump)
            if 'files' in args:
                self.assertIn('--data-only', args)
                data = COPY
            else:
                self.assertIn('/dev/null', args)
                data = b''
        proc = mock.MagicMock()
        proc.stdout = io.BytesIO(data)
        proc.wait.return_value = 0
        proc.__enter__.return_value = proc
        return proc

    def test_roundtrip_matches_dump_not_live_state(self):
        for extra in ('.env', 'client.key', KEY + '.part', 'a' * 32):
            (self.blob.parent / extra).write_bytes(b'excluded')
        b.run(False)
        folder, = self.store.iterdir()
        self.assertEqual((folder / 'db.dump').read_bytes(), self.dump)
        info = json.loads((folder / 'manifest.json').read_bytes())
        self.assertEqual(info['files'], {KEY: [4, hashlib.sha256(b'data').hexdigest()]})
        self.assertEqual(info['database'], [len(self.dump), hashlib.sha256(self.dump).hexdigest()])
        archived = folder / 'files' / KEY[:2] / KEY
        self.assertEqual(list(archived.parent.iterdir()), [archived])
        self.blob.unlink()
        self.cmd.reset_mock()
        b.run(True)
        self.assertEqual(self.cmd.call_count, 2)
        self.assertTrue(all('pg_restore' in c.args[0] for c in self.cmd.call_args_list))
        archived.write_bytes(b'evil')
        with self.assertRaises(ValueError):
            b.run(True)

    def test_retention_ignores_foreign_extra_and_incomplete(self):
        with mock.patch.object(b, 'KEEP', 2):
            b.run(False)
            oldest, = self.store.iterdir()
            foreign = self.store / oldest.name.replace(INSTALL, 'e' * 32)
            partial = self.store / '.partial-previous'
            unrelated = self.store / (INSTALL + '-20200101T010000000000Z')
            for path in (foreign, partial, unrelated):
                path.mkdir(mode=0o700)
                (path / 'untouched').write_bytes(b'other')
            b.run(False)
            self.assertTrue(oldest.exists())
            self.blob.unlink()
            with self.assertRaises(OSError):
                b.run(False)
            self.assertTrue(oldest.exists())
            self.blob.write_bytes(b'data')
            b.run(False)
            self.assertFalse(oldest.exists())
            for path in (foreign, partial, unrelated):
                self.assertEqual((path / 'untouched').read_bytes(), b'other')
            self.assertEqual(len(list(self.store.iterdir())), 5)

    def test_no_overwrite_even_empty_directory(self):
        first = self.root / 'one'
        second = self.root / 'two'
        first.mkdir()
        second.mkdir()
        with self.assertRaises(OSError):
            b.move_new(first, second)
        self.assertTrue(first.exists() and second.exists())

    def test_preflight_low_space_without_dump(self):
        with mock.patch.object(b.shutil, 'disk_usage', return_value=mock.Mock(free=b.RESERVE)):
            with self.assertRaises(ValueError):
                b.run(False)
        self.cmd.assert_not_called()
        self.assertFalse(any(self.store.iterdir()))

    def test_bad_dump_or_interrupted_pg_never_publishes(self):
        for tool in ('pg_dump', 'pg_restore'):
            def failed(args, **kw):
                child = self.fake_pg(args, **kw)
                if tool in args and 'files' not in args:
                    child.wait.return_value = 2
                return child
            self.cmd.side_effect = failed
            with self.assertRaises(ValueError):
                b.run(False)
            self.assertFalse(any(self.store.iterdir()))
        self.cmd.side_effect = self.fake_pg
        self.dump = b'broken'
        with self.assertRaises(ValueError):
            b.run(False)
        self.assertFalse(any(self.store.iterdir()))

    def test_size_cap_and_missing_or_linked_blob(self):
        for limit in (len(self.dump) - 1, len(self.dump) + 3):
            with mock.patch.object(b, 'MAX_BYTES', limit), self.assertRaises(ValueError):
                b.run(False)
        self.blob.write_bytes(b'wrong size')
        with self.assertRaises(ValueError):
            b.run(False)
        self.blob.write_bytes(b'data')
        link = self.root / 'private.key'
        os.link(self.blob, link)
        with self.assertRaises(ValueError):
            b.run(False)
        self.assertFalse(any(self.store.iterdir()))
        self.assertEqual(link.read_bytes(), b'data')

    def test_replacement_during_dump(self):
        def swap(args, **kw):
            self.objects['vorkiri-pg-1']['Id'] = 'f' * 64
            return self.fake_pg(args, **kw)
        self.cmd.side_effect = swap
        with self.assertRaises(ValueError):
            b.run(False)
        self.assertFalse(any(self.store.iterdir()))

    def test_durable_publish_before_retention(self):
        b.run(False)
        first, = self.store.iterdir()
        original = b.sync_dir
        def fail_on_publish(path):
            if path == self.store:
                raise OSError('simulated fsync failure')
            original(path)
        with mock.patch.object(b, 'sync_dir', side_effect=fail_on_publish), mock.patch.object(b, 'KEEP', 1):
            with self.assertRaises(OSError):
                b.run(False)
        self.assertTrue(first.exists())
        self.assertEqual(len(list(self.store.iterdir())), 2)
        b.run(True)

    def test_no_fallback_to_older_when_latest_corrupt(self):
        b.run(False)
        b.run(False)
        previous, latest = sorted(self.store.iterdir())
        (latest / 'db.dump').write_bytes(b'PGDMP' + b'y' * 1024)
        self.cmd.reset_mock()
        with self.assertRaises(ValueError):
            b.run(True)
        self.cmd.assert_not_called()
        self.assertTrue(previous.exists())

    def test_timeout_not_swallowed_by_retention(self):
        b.run(False)
        with mock.patch.object(b, 'inventory', side_effect=TimeoutError), mock.patch.object(b, 'KEEP', 1):
            with self.assertRaises(TimeoutError):
                b.retain(list(self.store.iterdir()), INSTALL)


class Entry(unittest.TestCase):
    def test_sanitized_cli(self):
        output = io.StringIO()
        with redirect_stdout(output), redirect_stderr(output), \
             mock.patch.object(b, 'guard', return_value=nullcontext()), mock.patch.object(b, 'run') as work:
            self.assertEqual(b.main([]), 0)
            work.assert_called_once_with(False)
            self.assertEqual(b.main(['--verify-latest']), 0)
            work.assert_called_with(True)
            work.side_effect = RuntimeError('private-value')
            self.assertNotEqual(b.main([]), 0)
            self.assertNotEqual(b.main(['--private-value']), 0)
            self.assertNotEqual(b.main(['--verify']), 0)
            self.assertEqual(work.call_count, 3)
        self.assertEqual(output.getvalue().splitlines(), ['BACKUP_OK', 'VERIFY_OK', 'BACKUP_FAILED',
                                                         'BACKUP_FAILED', 'BACKUP_FAILED'])

    def test_refuse_wrong_host_or_directory(self):
        with mock.patch.object(Path, 'cwd', return_value=Path('/wrong')), \
             redirect_stdout(io.StringIO()), mock.patch.object(b, 'run') as work:
            self.assertNotEqual(b.main([]), 0)
            work.assert_not_called()


class Inspect(unittest.TestCase):
    def test_select_fields_only_on_local_socket(self):
        def output(args, **kw):
            self.assertEqual(args[0], '/usr/bin/docker')
            self.assertEqual(kw['env']['DOCKER_HOST'], 'unix:///run/docker.sock')
            self.assertEqual(kw['stderr'], b.sp.DEVNULL)
            self.assertEqual(args[2:4], ['inspect', '--format'])
            self.assertNotIn('.Config.Env', args[4])
            if args[1] == 'volume':
                values = ['vorkiri_db', 'local', 'local', None, '/data', {b.LABEL: INSTALL}]
            else:
                values = ['/vorkiri-pg-1', CID, True, {b.LABEL: INSTALL}, []]
            self.assertEqual(args[4].count('{{json .'), len(values))
            return mock.Mock(stdout=json.dumps(values).encode() + b'\n')
        with mock.patch.object(b.sp, 'run', side_effect=output):
            self.assertEqual(b.inspect('container', 'vorkiri-pg-1')['Id'], CID)
            self.assertEqual(b.inspect('volume', 'vorkiri_db')['Labels'][b.LABEL], INSTALL)


if __name__ == '__main__':
    unittest.main()