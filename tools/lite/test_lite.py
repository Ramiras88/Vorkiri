"""Check the isolated stack before any Docker operation; requires PyYAML."""
from pathlib import Path
import unittest
import yaml


class Lite(unittest.TestCase):
    def setUp(self):
        self.stack = yaml.safe_load(Path(__file__).with_name('compose.yaml').read_text('utf8'))
        self.services = self.stack['services']

    def test_isolated(self):
        self.assertEqual(set(self.services), {'pg', 'api', 'rtc', 'edge'})
        self.assertEqual(set(self.stack['networks']), {'default'})
        self.assertIs(self.stack['networks']['default']['internal'], True)
        for item in self.services.values():
            self.assertFalse(set(item) & {'ports', 'privileged', 'network_mode', 'build', 'devices'})
            self.assertEqual(set(item.get('networks', {'default': {}})), {'default'})
            self.assertEqual(item['pull_policy'], 'never')
            self.assertEqual(item['restart'], 'no')
            self.assertIn('no-new-privileges:true', item['security_opt'])
            self.assertFalse(any('docker.sock' in v for v in item.get('volumes', [])))

    def test_uploads_survive_container_recreation(self):
        api = self.services['api']
        self.assertIn('files:/data/files', api.get('volumes', []))
        self.assertIn('files', self.stack['volumes'])
        self.assertFalse(any(m.startswith('/data/files:') for m in api['tmpfs']))

    def test_capacity(self):
        total = 0
        for item in self.services.values():
            self.assertEqual(item['mem_limit'], item['memswap_limit'])
            self.assertRegex(item['mem_limit'], r'^\d+m$')
            total += int(item['mem_limit'][:-1])
        self.assertLessEqual(total, 480)
        self.assertIn('db:/var/lib/postgresql', self.services['pg']['volumes'])
        self.assertNotIn('cpus', self.services['rtc'])
        self.assertFalse(any('BITRATE' in n for n in self.services['api'].get('environment', {})))


class DeploymentPlan(unittest.TestCase):
    root = Path(__file__).resolve().parents[2]/'packaging'/'server-setup'

    def test_base_matches_exercised_lite_limits_and_persistence(self):
        base = yaml.safe_load((self.root/'compose.yaml').read_text('utf8'))
        lab = yaml.safe_load(Path(__file__).with_name('compose.yaml').read_text('utf8'))
        self.assertEqual(set(base['services']), set(lab['services']))
        self.assertIs(base['networks']['default']['internal'], True)
        for name, cfg in base['services'].items():
            self.assertEqual(cfg['mem_limit'], lab['services'][name]['mem_limit'])
            self.assertEqual(cfg['memswap_limit'], cfg['mem_limit'])
            self.assertFalse(set(cfg) & {'ports', 'privileged', 'network_mode', 'build', 'devices'})
            self.assertEqual(cfg['pull_policy'], 'never')
            self.assertNotIn('vklite27', str(cfg))
        self.assertEqual(set(base['volumes']), {'files', 'db'})
        self.assertIn('files:/data/files', base['services']['api']['volumes'])
        self.assertIn('db:/var/lib/postgresql', base['services']['pg']['volumes'])

    def test_standard_changes_resources_not_ports_or_volumes(self):
        overlay = yaml.safe_load((self.root/'standard.yaml').read_text('utf8'))
        self.assertEqual(set(overlay), {'services'})
        limits = {'pg': 384, 'api': 320, 'rtc': 320, 'edge': 128}
        self.assertEqual(set(overlay['services']), set(limits))
        for name, cfg in overlay['services'].items():
            self.assertLessEqual(set(cfg), {'mem_limit', 'memswap_limit', 'environment', 'command'})
            self.assertEqual(cfg['mem_limit'], str(limits[name])+'m')
            self.assertEqual(cfg['memswap_limit'], cfg['mem_limit'])


class Recovery(unittest.TestCase):
    def test_restore_will_not_overwrite_data(self):
        import tempfile
        from snapshot import copy_files
        with tempfile.TemporaryDirectory(dir=Path.cwd()) as temp:
            src, dst = Path(temp)/'source', Path(temp)/'destination'
            (src/'bd').mkdir(parents=True)
            (src/'bd'/('bd'*16)).write_bytes(b'valid file')
            dst.mkdir()
            (dst/'existing').write_bytes(b'keep')
            with self.assertRaises(ValueError):
                copy_files(src, dst)
            self.assertEqual((dst/'existing').read_bytes(), b'keep')
            self.assertEqual(len(list(dst.iterdir())), 1)

    def test_incomplete_or_corrupt_snapshot_rejected_before_restore(self):
        import tempfile
        from snapshot import seal, verify
        with tempfile.TemporaryDirectory(dir=Path.cwd()) as temp:
            root = Path(temp)
            (root/'files'/'ab').mkdir(parents=True)
            data = root/'files'/'ab'/('ab'*16)
            data.write_bytes(b'attachment')
            dump = root/'db.dump'
            dump.write_bytes(b'PGDMPpayload')
            with self.assertRaises((ValueError, OSError)):
                verify(root)
            seal(root)
            verify(root)
            with self.assertRaises(FileExistsError):
                seal(root)
            data.write_bytes(b'ATTACHMENT')
            with self.assertRaises(ValueError):
                verify(root)
            data.write_bytes(b'attachment')
            dump.write_bytes(b'PGDMPchanged')
            with self.assertRaises(ValueError):
                verify(root)
            dump.write_bytes(b'PGDMPpayload')
            (root/'files'/'ab'/'extra').write_bytes(b'unknown')
            with self.assertRaises(ValueError):
                verify(root)


class Metrics(unittest.TestCase):
    def test_soak_rejects_missing_intervals_and_silent_paths(self):
        from report import validate_windows
        good = [[992] * 6 for _ in range(60)]
        validate_windows(good, 600, 3)
        for invalid in [good[:-1], good[:-1]+[[1000]*5], good[:-1]+[[999]*5+[100]]]:
            with self.assertRaises(ValueError):
                validate_windows(invalid, 600, 3)

    def test_peak_is_cumulative_and_voice_is_windowed(self):
        from report import stats
        unit = 1024 * 1024
        rows = [dict(t=t, available=400*unit, swap=0, all=[cur*unit, 300*unit, 0, 0, 0])
                for t, cur in [(1, 260), (2, 170), (3, 180), (4, 240)]]
        summary = stats(rows, 2, 4)
        self.assertEqual(summary['sample_max_MiB'], 180)
        self.assertEqual(summary['lifetime_peak_MiB'], 300)
        self.assertEqual(summary['median_MiB'], 175)
        with self.assertRaises(ValueError):
            stats(rows, 6, 8)


if __name__ == '__main__':
    unittest.main()
