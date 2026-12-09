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
