"""Offline checks for isolation and cleanup; no Docker daemon required."""
from contextlib import nullcontext
import subprocess
import sys
import unittest
from pathlib import Path
from unittest.mock import MagicMock, Mock, call, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import restore_api as api

KEY = 'b' * 32
CID = 'c' * 64


class Readiness(unittest.TestCase):
    ip = '172.21.0.2'
    health = ('exec', CID, '/usr/local/bin/sivryn-server', 'healthcheck')

    def setUp(self):
        self.callback = Mock(return_value=True)
        self.healthcheck = Mock(return_value=b'')
        self.running = Mock(return_value='true')
        self.sleep = Mock()
        self.setup_sql = Mock()

    def recover(self):
        directory = MagicMock()
        directory.is_symlink.return_value = False
        root = MagicMock()
        (root / 'edge.conf').read_text.return_value = 'ssl_verify_client on; http://api:8080'

        def inspect(kind, ident, fmt):
            if fmt == '{{.State.Running}}':
                return self.running(ident)
            return {'{{.Internal}} {{.Driver}}': 'true bridge',
                    '{{json .NetworkSettings.Networks}}': '{"lab":{"NetworkID":"net","IPAddress":"172.21.0.2"}}',
                    '{{len .HostConfig.PortBindings}}': '0'}[fmt]

        def docker(*args, **kwargs):
            if args[:4] == ('exec', '-i', 'pg', 'psql'):
                return self.setup_sql()
            self.assertEqual(args, self.health)
            return self.healthcheck()

        with patch.multiple(api, ROOT=root, Path=MagicMock(), tempfile=MagicMock(), os=Mock(),
                            resource=Mock(return_value=nullcontext('net')), source_image=Mock(),
                            service=Mock(side_effect=[nullcontext(CID), nullcontext('edge')]),
                            drill=lambda _, probe, network: probe('pg', 'files', directory),
                            inspect=inspect, docker=docker), patch.object(api.time, 'sleep', self.sleep):
            api.recovered(Mock(), self.callback)

    def test_waits_for_api_then_retries_only_pre_login_tcp_refusal(self):
        self.healthcheck.side_effect = [subprocess.CalledProcessError(1, self.health), b'', b'']
        self.callback.side_effect = [False, True]
        self.recover()
        self.assertEqual(self.running.call_args_list, [call(CID), call('edge')] * 3)
        self.assertEqual(self.healthcheck.call_count, 3)
        self.assertEqual(self.sleep.call_args_list, [call(1), call(1)])
        self.assertEqual(self.callback.call_args_list, [call(self.ip), call(self.ip)])
        self.setup_sql.assert_called_once()

    def test_unhealthy_api_times_out_without_login(self):
        self.healthcheck.side_effect = subprocess.CalledProcessError(1, self.health)
        with self.assertRaises(TimeoutError):
            self.recover()
        self.assertEqual(self.healthcheck.call_count, 35)
        self.callback.assert_not_called()
        self.setup_sql.assert_called_once()

    def test_healthcheck_execution_timeout_is_not_retried(self):
        self.healthcheck.side_effect = subprocess.TimeoutExpired(self.health, 180)
        with self.assertRaises(subprocess.TimeoutExpired):
            self.recover()
        self.healthcheck.assert_called_once()
        self.callback.assert_not_called()

    def test_callback_failure_is_not_replayed(self):
        self.callback.side_effect = subprocess.CalledProcessError(1, 'after login')
        with self.assertRaises(subprocess.CalledProcessError):
            self.recover()
        self.healthcheck.assert_called_once()
        self.callback.assert_called_once_with(self.ip)
        self.sleep.assert_not_called()


class Isolation(unittest.TestCase):
    def test_only_private_bridge_addresses(self):
        for value in ('0.0.0.0', '127.0.0.1', '1.1.1.1', '169.254.1.1', '::1', '224.1.2.3'):
            with self.subTest(value=value), self.assertRaises(ValueError):
                api.bridge_ip(value)
        self.assertEqual(api.bridge_ip('172.21.0.2'), '172.21.0.2')

    def test_no_external_network_for_ordinary_drill(self):
        for network in ('host', 'bridge', CID):
            with self.assertRaises(ValueError):
                api.drill(None, network=network)
        with self.assertRaises(ValueError):
            api.drill(None, network='host', probe=lambda *_: None)

    def test_timeout_removes_only_verified_objects(self):
        for role in ('net', 'api', 'edge'):
            kind = 'network' if role == 'net' else 'container'
            name = ('/' if role != 'net' else '') + 'vk-restore-' + KEY + '-' + role
            for mismatch in ('', 'id', 'name', 'label'):
                with self.subTest(role=role, mismatch=mismatch):
                    identity = [CID, name, KEY + '-' + role]
                    if mismatch:
                        identity[('id', 'name', 'label').index(mismatch)] = 'other'
                    replies = [b'', TimeoutError(), CID.encode(), ' '.join(identity).encode(), b'', b'']
                    with patch.object(api, 'docker', side_effect=replies) as docker:
                        with self.assertRaises(ValueError if mismatch else TimeoutError):
                            with api.resource(KEY, role):
                                self.fail('unexpected resource')
                    removals = [c.args for c in docker.call_args_list if 'rm' in c.args]
                    expected = (kind, 'rm', CID) if role == 'net' else (kind, 'rm', '-f', CID)
                    self.assertEqual(removals, [] if mismatch else [expected])

    def test_refuse_preexisting_label(self):
        with patch.object(api, 'docker', return_value=CID.encode()) as docker:
            with self.assertRaises(ValueError):
                with api.resource(KEY, 'net'):
                    self.fail('unexpected resource')
        self.assertEqual(docker.call_count, 1)
        self.assertEqual(docker.call_args.args[:2], ('network', 'ls'))


if __name__ == '__main__':
    unittest.main()
