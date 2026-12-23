"""Offline update contract. No system services or real Docker access."""
import os
from pathlib import Path
import ssl
import tempfile
import unittest
from unittest.mock import call, patch

import update as u

KEY = 'b' * 32
GEN = 'd' * 32
OLD, NEW = ('sha256:' + x * 64 for x in '12')
ENV = (f'VK_PG_IMAGE="vorkiri-pg:{KEY}"\nVK_RTC_IMAGE="vorkiri-rtc:{KEY}"\n'
       f'VK_EDGE_IMAGE="vorkiri-edge:{KEY}"\nVK_SIGNAL="wss://192.0.2.1:18443"\n'
       f'VK_API_IMAGE="vorkiri-api:{KEY}"\nVK_DB_VOLUME="vorkiri_db"\n'
       'VK_FILES_VOLUME="vorkiri_files"\nVK_NAME="Тест"\n').encode()


class Plan(unittest.TestCase):
    def test_selects_both_fresh_volumes_and_preserves_name(self):
        data = u.select(ENV, KEY, NEW, GEN)
        self.assertIn(b'VK_API_IMAGE="' + NEW.encode() + b'"', data)
        for kind in ('db', 'files'):
            self.assertIn(f'VK_{kind.upper()}_VOLUME="vorkiri_{kind}_{GEN}"'.encode(), data)
        self.assertEqual(data.splitlines()[-1], ENV.splitlines()[-1])
        again = u.select(data, KEY, OLD, 'e' * 32)
        self.assertNotIn(GEN.encode(), again)

    def test_reject_ambiguous_source_and_mutable_image(self):
        for env in (ENV + ENV, ENV.replace(b'_db', b'_other'), ENV.replace(KEY.encode(), GEN.encode()),
                    ENV.replace(b'_db', b'_db_' + KEY.encode()), ENV + b'COMPOSE_FILE="other"\n',
                    ENV.replace(b'192.0.2.1', b'192.0.2.999')):
            with self.assertRaises(ValueError):
                u.select(env, KEY, NEW, GEN)
        for tag in ('latest', 'api:latest', NEW.upper(), NEW + '\n', NEW[:-1]):
            with self.assertRaises(ValueError):
                u.select(ENV, KEY, tag, GEN)


class Transaction(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR'))
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.enterContext(patch.object(u, 'ROOT', self.root))
        self.env = self.root / '.env'
        self.env.write_bytes(ENV)
        self.env.chmod(0o600)
        self.events = []
        self.fail_at = set()
        self.job = u.Switch(KEY, OLD, NEW, GEN)
        for name in ('pause', 'snapshot', 'clone', 'start', 'verify', 'open_edge'):
            self.enterContext(patch.object(self.job, name, side_effect=lambda *a, n=name: self.step(n, *a)))

    def step(self, name, *args):
        self.assertTrue((self.root / 'update.pending').exists())
        event = name if not args else (name, args[0])
        self.events.append(event)
        if event in self.fail_at:
            raise RuntimeError

    def test_orders_backup_before_clone_and_checks_before_open(self):
        self.assertEqual(self.job.apply(), 'UPDATED')
        self.assertEqual(self.events, ['pause', 'snapshot', 'clone', ('start', NEW), ('verify', NEW), 'open_edge'])
        self.assertEqual(self.env.read_bytes(), u.select(ENV, KEY, NEW, GEN))
        self.assertFalse((self.root / 'update.pending').exists())

    def test_every_preopen_failure_restores_before_exposure(self):
        for event in ('pause', 'snapshot', 'clone', ('start', NEW), ('verify', NEW)):
            with self.subTest(event=event):
                self.fail_at = {event}
                self.events.clear()
                self.assertEqual(self.job.apply(), 'ROLLED_BACK')
                self.assertEqual(self.events[-3:], [('start', OLD), ('verify', OLD), 'open_edge'])
                self.assertEqual(self.env.read_bytes(), ENV)
                self.assertNotIn(('start', NEW), self.events if isinstance(event, str) else [])
                self.assertFalse((self.root / 'update.pending').exists())

    def test_failed_rollback_remains_recoverable(self):
        self.fail_at = {('verify', NEW), ('start', OLD)}
        with self.assertRaises(RuntimeError):
            self.job.apply()
        self.assertNotIn('open_edge', self.events)
        self.fail_at.clear()
        self.assertEqual(self.job.recover(), 'ROLLED_BACK')
        self.assertEqual(self.env.read_bytes(), ENV)

    def test_do_not_discard_possible_writes_after_open(self):
        self.fail_at = {'open_edge'}
        with self.assertRaises(RuntimeError):
            self.job.apply()
        self.fail_at.clear()
        self.assertEqual(self.job.recover(), 'UPDATED')
        self.assertNotIn(('start', OLD), self.events)
        self.assertEqual(self.env.read_bytes(), u.select(ENV, KEY, NEW, GEN))

    def test_fresh_recover_resumes_opening_from_journal(self):
        self.fail_at = {'open_edge'}
        with self.assertRaises(RuntimeError):
            self.job.apply()
        with patch.object(u, 'installation', return_value=KEY), patch.object(u, 'backup', create=True) as backup, \
                patch.object(u, 'ready', return_value=('pg', 'files')) as ready, \
                patch.object(u.Switch, 'open_edge', autospec=True) as opening, patch.object(u.Switch, 'start') as start:
            self.assertEqual(u.dispatch(['--recover']), 'UPDATED')
            start.assert_not_called()
            opening.assert_called_once()
            recovered, = opening.call_args.args
            self.assertIsNot(recovered, self.job)
            self.assertEqual(recovered.original, ENV)
            backup.run.assert_called_once_with(True)
            self.assertEqual(ready.call_args_list, [call(KEY, NEW), call(KEY, NEW)])
            self.assertEqual(self.env.read_bytes(), u.select(ENV, KEY, NEW, GEN))
            self.assertEqual(u.dispatch(['--recover']), 'NOTHING_PENDING')

    def test_foreign_pending_file_blocks_all_changes(self):
        (self.root / 'update.pending').write_bytes(b'other')
        with self.assertRaises(ValueError):
            self.job.apply()
        self.assertEqual(self.events, [])
        self.assertEqual(self.env.read_bytes(), ENV)


class Clone(unittest.TestCase):
    def test_compare_every_file_and_reject_links(self):
        with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as d:
            root = Path(d)
            item = root / 'blob'
            item.write_bytes(b'123')
            sig = u.inventory(root)
            item.write_bytes(b'321')
            self.assertNotEqual(sig, u.inventory(root))
            os.link(item, root / 'alias')
            with self.assertRaises(ValueError):
                u.inventory(root)

    def test_refuse_foreign_container_even_if_named_correctly(self):
        labels = {u.LABEL: KEY, 'com.docker.compose.service': 'pg', 'com.docker.compose.project': 'vorkiri'}
        doc = dict(Name='/vorkiri-pg-1', Id='a' * 64, Labels=labels, Running=True)
        with patch.object(u, 'inspect', return_value=doc):
            self.assertEqual(u.container(KEY, 'pg'), doc['Id'])
            for k in labels:
                with patch.dict(labels, {k: 'wrong'}), self.assertRaises(ValueError):
                    u.container(KEY, 'pg')


class Gate(unittest.TestCase):
    def test_refuse_mutable_missing_or_same_candidate_before_snapshot(self):
        for candidate in ('bad', OLD, NEW):
            with patch.object(u, 'validate_image', side_effect=[OLD, OLD]), self.assertRaises(ValueError):
                u.validate_pair('vorkiri-api:' + KEY, candidate)

    def test_dry_run_checks_baseline_but_does_not_arm(self):
        with patch.object(u, 'preflight', return_value=KEY) as pre, patch.object(u.Switch, 'apply') as update:
            self.assertEqual(u.dispatch(['--check', NEW]), 'READY')
            pre.assert_called_once_with(NEW)
            update.assert_not_called()

    def test_apply_requires_oneshot_worker_before_snapshot(self):
        props = {'MainPID': str(os.getpid()), 'OnFailure': u.SERVICE, 'Type': 'oneshot'}

        def show(*args):
            self.assertEqual(args, ('systemctl', 'show', 'vorkiri-update.service', '-p', args[4], '--value'))
            return props[args[4]]

        with patch.object(u, 'preflight') as pre, patch.object(u, 'run', side_effect=show), \
                patch.object(u, 'snapshot_settings') as snapshot:
            job = pre.return_value
            for kind in ('simple', 'exec', '', 'oneshot-extra'):
                with self.subTest(kind=kind), patch.dict(props, Type=kind), self.assertRaises(ValueError):
                    u.dispatch(['--apply', NEW])
            snapshot.assert_not_called()
            job.apply.assert_not_called()
            self.assertEqual(u.dispatch(['--apply', NEW]), job.apply.return_value)
            snapshot.assert_called_once_with(job)
            job.apply.assert_called_once_with()

    def test_invalid_args_do_not_enter_worker(self):
        with patch.object(u, 'preflight') as pre:
            for args in ([], ['--apply'], ['--recover', NEW], ['--apply', 'latest'], ['--check', NEW, OLD]):
                with self.assertRaises(ValueError):
                    u.dispatch(args)
            pre.assert_not_called()


class Rollback(unittest.TestCase):
    def test_reject_candidate_that_lost_readiness_during_checks(self):
        job = u.Switch(KEY, OLD, NEW, GEN)
        job.rows, job.blobs = 'rows', 'blobs'
        with patch.object(u, 'backup', create=True) as backup, patch.object(u, 'ready') as ready, \
                patch.object(u, 'db_state', return_value=job.rows) as rows, \
                patch.object(u, 'inventory', return_value=job.blobs) as blobs:
            ready.side_effect = [('pg', 'files'), TimeoutError]
            with self.assertRaises(TimeoutError):
                job.verify(NEW)
            rows.assert_called_once_with('pg')
            blobs.assert_called_once_with('files')
            backup.run.assert_called_once_with(True)
            self.assertEqual(ready.call_args_list, [call(KEY, NEW), call(KEY, NEW)])

    def test_failed_backup_is_not_required_to_open_original(self):
        from unittest.mock import Mock
        helper = Mock()
        helper.run.side_effect = ValueError('bad previous snapshot')
        with patch.object(u, 'ready', return_value=('pg', 'files')), patch.object(u, 'backup', helper, create=True):
            job = u.Switch(KEY, OLD, NEW, GEN)
            job.verify(OLD)
            helper.run.assert_not_called()
            with self.assertRaises(ValueError):
                job.verify(NEW)


class Gateway(unittest.TestCase):
    def setUp(self):
        self.job = u.Switch(KEY, OLD, NEW, GEN)
        self.job.original = ENV
        self.enterContext(patch.object(u, 'container', return_value='edge'))
        self.docker = self.enterContext(patch.object(u, 'docker'))
        self.read = self.enterContext(patch.object(u, 'read', return_value=b'fixture CA'))
        self.connect = self.enterContext(patch('socket.create_connection'))
        self.sleep = self.enterContext(patch.object(u.time, 'sleep'))
        self.trust = self.enterContext(patch.object(ssl.SSLContext, 'load_verify_locations'))
        self.wrap = self.enterContext(patch.object(ssl.SSLContext, 'wrap_socket', autospec=True))

    def test_local_tls_uses_original_ip_and_installation_ca_after_nginx_test(self):
        def connect(address, timeout):
            self.docker.assert_called_with('exec', 'edge', 'nginx', '-t')
            self.assertEqual(address, ('127.0.0.1', 18443))
            self.assertGreater(timeout, 0)
            if self.connect.call_count == 1:
                raise ConnectionRefusedError
            return self.connect.return_value

        self.connect.side_effect = connect
        self.job.open_edge()
        self.assertEqual(self.connect.call_count, 2)
        self.read.assert_called_once_with(u.ROOT / 'cert/ca.pem')
        self.trust.assert_called_once_with(cadata='fixture CA')
        self.wrap.assert_called_once()
        context, sock = self.wrap.call_args.args
        self.assertIs(sock, self.connect.return_value.__enter__.return_value)
        self.assertEqual(self.wrap.call_args.kwargs, {'server_hostname': '192.0.2.1'})
        self.assertEqual(context.minimum_version, ssl.TLSVersion.TLSv1_3)
        self.assertEqual(context.verify_mode, ssl.CERT_REQUIRED)
        self.assertTrue(context.check_hostname)

    def test_no_retry_on_tls_verification_failure(self):
        self.wrap.side_effect = ssl.SSLCertVerificationError
        with self.assertRaises(ssl.SSLCertVerificationError):
            self.job.open_edge()
        self.connect.assert_called_once()
        self.sleep.assert_not_called()

    def test_socket_startup_retries_are_bounded(self):
        self.connect.side_effect = [ConnectionRefusedError] * 11
        with self.assertRaises(ConnectionRefusedError):
            self.job.open_edge()
        self.assertLessEqual(self.connect.call_count, 10)
        self.wrap.assert_not_called()


class Interrupted(unittest.TestCase):
    def test_scheduled_backup_cannot_publish_half_switched_data(self):
        import backup
        from contextlib import nullcontext, redirect_stdout
        import io
        with tempfile.TemporaryDirectory(dir=os.environ.get('TMPDIR')) as d:
            root = Path(d)
            (root / 'update.pending').touch()
            with patch.object(backup, 'ROOT', root), patch.object(backup, 'guard', nullcontext), \
                    patch.object(backup, 'run') as save, redirect_stdout(io.StringIO()):
                self.assertEqual(backup.main([]), 1)
                save.assert_not_called()

    def test_recovery_is_success_but_failed_update_is_not(self):
        self.assertEqual(u.exit_code(['--recover'], 'ROLLED_BACK'), 0)
        self.assertEqual(u.exit_code(['--apply', NEW], 'ROLLED_BACK'), 3)
