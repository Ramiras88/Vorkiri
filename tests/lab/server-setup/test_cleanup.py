"""Offline regression tests: python -IB tests/lab/server-setup/test_cleanup.py -v"""
import contextlib
import importlib.util
import io
from pathlib import Path
import subprocess
import unittest
from unittest.mock import MagicMock, patch

SOURCE = Path(__file__).with_name('restore_check.py')
spec = importlib.util.spec_from_file_location('restore_check', SOURCE)
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)
KEY = 'b' * 32
CID = 'c' * 64
DB, FILES = ('vk-check-' + KEY + suffix for suffix in ('-db', '-files'))
FILTER = 'label=' + check.LABEL + '=' + KEY
PRIVATE = 'synthetic-private-docker-error'


class CleanupTest(unittest.TestCase):
    def setUp(self):
        root = MagicMock()
        install = 'a' * 32
        child = (root / 'committed')
        child.read_text.return_value = install
        snapshot = MagicMock()
        snapshot.name = install + '-20261223T123456000000Z'
        child.iterdir.return_value = [snapshot]
        (snapshot / 'manifest.json').read_bytes.return_value = b'{"files": {}}'
        self.backup = MagicMock()
        self.backup.identity.return_value = install
        self.backup.source.return_value = ('e' * 64, MagicMock())
        self.backup.inspect.side_effect = self.inspect
        data = self.backup.VOLUMES / DB / '_data'
        data.resolve.return_value = data
        data.samefile.return_value = False
        self.mountpoint = str(data)
        self.volumes = {}
        self.containers = {}
        self.attempts = []
        self.scans = []
        self.fail_scan = set()
        self.omit = set()
        self.linger = set()
        self.fail_inspect = []
        self.fail_remove = set()
        self.timeout = False
        self.on_run = lambda: None
        self.output = io.StringIO()
        for p in (patch.object(check, 'ROOT', root),
                  patch.object(check.secrets, 'token_hex', return_value=KEY),
                  patch.object(check, 'fingerprint', return_value={'files': (0,), 'messages': (1,)}),
                  patch.object(check, 'docker', self.docker),
                  patch.object(subprocess, 'run', side_effect=AssertionError('no subprocess'))):
            p.start()
            self.addCleanup(p.stop)

    def inspect(self, kind, ident):
        if ident in self.fail_inspect:
            self.fail_inspect.remove(ident)
            raise RuntimeError(PRIVATE)
        return {'volume': self.volumes, 'container': self.containers}[kind][ident]

    def docker(self, *args, stream=None):
        if args[0] == 'inspect':
            return b'sha256:' + b'd' * 64
        if args[:2] == ('volume', 'create'):
            name = args[-1]
            self.assertEqual(args[args.index('--label') + 1], FILTER[6:])
            self.volumes[name] = dict(Name=name, Labels={check.LABEL: KEY},
                                      Mountpoint=self.mountpoint, Driver='local', Options=None)
            return name.encode()
        if args[0] == 'run':
            self.assertEqual(args[args.index('--label') + 1], FILTER[6:])
            name = args[args.index('--name') + 1] if '--name' in args else 'random'
            self.assertIn(KEY, name)
            self.containers[CID] = dict(Name='/' + name, Id=CID, Labels={check.LABEL: KEY})
            self.on_run()
            if self.timeout:
                raise subprocess.TimeoutExpired(PRIVATE, 180)
            return CID.encode()
        if args[0] == 'exec':
            return b'postgres' if 'cat' in args else b''
        if args[0] == 'ps' or args[:2] == ('volume', 'ls'):
            containers = args[0] == 'ps'
            records = self.containers if containers else self.volumes
            if '--filter' in args:
                self.assertEqual(args[args.index('--filter') + 1], FILTER)
                self.scans.append(args[0])
                if args[0] in self.fail_scan:
                    self.fail_scan.remove(args[0])
                    raise RuntimeError(PRIVATE)
                if containers:
                    self.assertIn('-aq', args)
                    if '--no-trunc' not in args:
                        return '\n'.join(cid[:12] for cid in records).encode()
                # Simulate stale list results; inspect must independently verify ownership.
                records = [ident for ident in records if ident not in self.omit]
            return '\n'.join(records).encode()
        if args[1] == 'rm':
            ident = args[-1]
            self.attempts.append(ident)
            if ident in self.fail_remove:
                raise RuntimeError(PRIVATE)
            if ident not in self.linger:
                del {'container': self.containers, 'volume': self.volumes}[args[0]][ident]
            return ident.encode()
        self.fail('unexpected Docker operation')

    def drill(self):
        with contextlib.redirect_stdout(self.output), contextlib.redirect_stderr(self.output):
            return check.drill(self.backup)

    def tearDown(self):
        self.assertEqual(self.output.getvalue(), '')

    def test_create_succeeded_then_inspect_failed(self):
        self.fail_inspect = [DB]
        with self.assertRaises((RuntimeError, ValueError)) as error:
            self.drill()
        self.assertEqual(self.attempts, [DB])
        self.assertIsInstance(error.exception, RuntimeError)
        self.assertFalse(self.volumes)

    def test_run_timeout_without_id(self):
        self.timeout = True
        with self.assertRaises((subprocess.TimeoutExpired, ValueError)) as error:
            self.drill()
        self.assertEqual(self.attempts, [CID, DB, FILES])
        self.assertIsInstance(error.exception, subprocess.TimeoutExpired)
        self.assertFalse(self.containers or self.volumes)

    def test_failed_removals_do_not_stop_cleanup(self):
        self.fail_remove = {CID, DB}
        with self.assertRaises((ValueError, RuntimeError)) as error:
            self.drill()
        self.assertEqual(self.attempts, [CID, DB, FILES])
        self.assertNotIn(PRIVATE, str(error.exception))
        self.assertNotIn(FILES, self.volumes)

    def test_normal_cleanup_checks_both_lists_again(self):
        self.assertEqual(self.drill(), (2, 1, 0, 0))
        self.assertEqual(self.attempts, [CID, DB, FILES])
        self.assertEqual(self.scans[-4:], ['ps', 'volume', 'ps', 'volume'])
        self.assertFalse(self.containers or self.volumes)

    def test_inspect_failure_does_not_skip_other_volume(self):
        self.on_run = lambda: self.fail_inspect.extend([CID, DB])
        with self.assertRaises(ValueError) as error:
            self.drill()
        self.assertEqual(self.attempts, [FILES])
        self.assertNotIn(PRIVATE, str(error.exception))

    def test_scan_failure_still_checks_known_resources_and_fails(self):
        self.on_run = lambda: self.fail_scan.update(['ps', 'volume'])
        with self.assertRaises(ValueError) as error:
            self.drill()
        self.assertEqual(self.attempts, [CID, DB, FILES])
        self.assertNotIn(PRIVATE, str(error.exception))
        self.assertFalse(self.containers or self.volumes)

    def test_remaining_container_fails_but_volume_check_still_runs(self):
        self.linger.add(CID)
        with self.assertRaises(ValueError):
            self.drill()
        self.assertEqual(self.scans[-2:], ['ps', 'volume'])
        self.assertEqual(self.attempts, [CID, DB, FILES])

    def test_stale_list_cannot_override_owner_labels(self):
        def change_owner():
            self.containers[CID]['Labels'] = {check.LABEL: 'other'}
            self.volumes[DB]['Labels'] = {check.LABEL: 'other'}
        self.on_run = change_owner
        with self.assertRaises(ValueError):
            self.drill()
        self.assertEqual(self.attempts, [FILES])

    def test_mismatched_inspected_identifiers(self):
        def change_ids():
            self.containers[CID]['Id'] = 'f' * 64
            self.volumes[DB]['Name'] = FILES
        self.on_run = change_ids
        with self.assertRaises(ValueError):
            self.drill()
        self.assertEqual(self.attempts, [FILES])

    def test_missing_known_objects_cannot_silently_pass(self):
        def lose_labels():
            self.containers[CID]['Labels'] = {}
            self.volumes[DB]['Labels'] = {}
            self.omit.update([CID, DB])
        self.on_run = lose_labels
        with self.assertRaises(ValueError):
            self.drill()
        self.assertEqual(self.attempts, [FILES])

    def test_known_id_cannot_be_replaced_by_same_named_container(self):
        def replace_container():
            other = 'f' * 64
            self.containers[other] = dict(self.containers.pop(CID), Id=other)
        self.on_run = replace_container
        with self.assertRaises(ValueError):
            self.drill()
        self.assertEqual(self.attempts, [DB, FILES])

    def test_timeout_skips_unexpected_names_and_short_ids(self):
        def add_unrelated():
            self.volumes['foreign'] = dict(self.volumes[DB], Name='foreign')
            self.containers['f' * 64] = dict(self.containers[CID], Name='/foreign', Id='f' * 64)
            self.containers['abcd'] = dict(self.containers[CID], Id='abcd')
            self.containers[CID] = self.containers.pop(CID)
        self.on_run = add_unrelated
        self.timeout = True
        with self.assertRaises(ValueError):
            self.drill()
        self.assertEqual(self.attempts, [CID, DB, FILES])
        self.assertIn('foreign', self.volumes)

    def test_preexisting_volume_is_not_ours_even_with_matching_label(self):
        self.volumes[DB] = dict(Name=DB, Labels={check.LABEL: KEY})
        with self.assertRaises(ValueError):
            self.drill()
        self.assertEqual(self.attempts, [])

    def test_preexisting_container_is_not_ours_even_with_matching_label(self):
        self.containers[CID] = dict(Id=CID, Name='/vk-check-' + KEY + '-pg', Labels={check.LABEL: KEY})
        with self.assertRaises(ValueError):
            self.drill()
        self.assertEqual(self.attempts, [DB, FILES])


if __name__ == '__main__':
    unittest.main()
