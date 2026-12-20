import importlib.util
import json
from pathlib import Path
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('monitor', Path(__file__).resolve().parents[1] / 'scripts/monitor_selfdev_release.py')
monitor = importlib.util.module_from_spec(spec)
spec.loader.exec_module(monitor)
SHA = 'a' * 40


class MonitorTests(unittest.TestCase):
    def test_publication_requires_exact_tag_and_assets(self):
        release = dict(tag_name='v1.4.2', target_commitish=SHA, draft=False, assets=[
            dict(name=n, state='uploaded', size=10) for n in ('SHA256SUMS', 'jcode-linux-x86_64.tar.gz')])
        for changes, resolved, expected in [({}, SHA, 'published'), ({}, 'b' * 40, 'waiting'),
                                            ({'draft': True}, SHA, 'waiting'), ({'assets': []}, SHA, 'waiting')]:
            with patch.object(monitor, 'gh', side_effect=[json.dumps([release | changes]), resolved]):
                self.assertEqual(monitor.probe(SHA, None)[0], expected)

    def test_failed_run(self):
        with patch.object(monitor, 'gh', return_value='{"status":"completed","conclusion":"failure"}'):
            self.assertEqual(monitor.probe(SHA, '123'), ('failed', 'Actions run 123: failure'))

    def test_snapshot_building_does_not_require_a_release_yet(self):
        with patch.object(monitor, 'gh', return_value='{"status":"queued","conclusion":""}') as gh:
            self.assertEqual(monitor.probe(SHA, '123', snapshot=True),
                             ('waiting', 'Linux and macOS snapshot run 123: queued'))
            self.assertEqual(gh.call_count, 1)

    def test_publisher_selection(self):
        self.assertFalse(monitor.snapshot_command(['gh', 'workflow', 'run', 'selfdev-linux.yml']))
        self.assertTrue(monitor.snapshot_command(['gh', 'workflow', 'run', 'selfdev-snapshot.yml', '--repo', monitor.REPO]))
        self.assertFalse(monitor.snapshot_command(['bash', 'scripts/publish_linux_release_direct.sh', SHA]))

    def test_snapshot_contract(self):
        linux, mac = monitor.SNAPSHOT_ARCHIVES
        checksum = 'c' * 64
        assets = [dict(name=n, id=i, size=42, state='uploaded', digest=f'sha256:{checksum}')
                  for i, n in enumerate((linux, mac, 'SHA256SUMS'))]
        tag = f'selfdev-{SHA}'
        release = dict(tag_name=tag, prerelease=True, draft=False, assets=assets)
        manifest = '\n'.join(f'{checksum}  {n}' for n in (linux, mac))
        for changes, resolved, sums, expected in [
                ({}, SHA, manifest, 'published'), ({'tag_name': 'v1.2.3'}, SHA, manifest, 'waiting'),
                ({'draft': True}, SHA, manifest, 'waiting'), ({'prerelease': False}, SHA, manifest, 'waiting'),
                ({}, 'b' * 40, manifest, 'waiting'), ({}, SHA, manifest.splitlines()[0], 'waiting'),
                ({}, SHA, manifest.replace(checksum, 'd' * 64), 'waiting'),
                *[({'assets': assets[:i] + assets[i+1:]}, SHA, manifest, 'waiting') for i in range(3)],
                ({'assets': [assets[0], assets[1] | {'size': 0}, assets[2]]}, SHA, manifest, 'waiting')]:
            with self.subTest(changes=changes, resolved=resolved, sums=sums), patch.object(
                    monitor, 'gh', side_effect=[json.dumps(release | changes), resolved, sums]) as gh:
                self.assertEqual(monitor.probe(SHA, None, snapshot=True)[0], expected)
                self.assertEqual(gh.call_args_list[0].args, ('api', f'{monitor.API}/releases/tags/{tag}'))
