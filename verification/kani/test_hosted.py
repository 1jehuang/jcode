"""Fast checks on source mutation and proof evidence, without invoking Kani."""
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import hosted


class HostedProofTests(unittest.TestCase):
    def test_controls_change_only_the_expected_site_not_the_harness(self):
        source = (hosted.ROOT / hosted.SCOPE).read_text()
        proof = (hosted.ROOT / hosted.HARNESS).read_text()
        for name, old, new, harness, failure in hosted.MUTATIONS:
            with self.subTest(name=name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                hosted.make_mutant(root, old, new)
                self.assertIn(harness, hosted.HARNESSES)
                self.assertIn(f'fn {harness}()', proof)
                self.assertIn(f'"{failure}"', proof)
                self.assertEqual((root / hosted.HARNESS).read_text(), proof)
                self.assertEqual((root / hosted.SCOPE).read_text(), source.replace(old, new, 1))
                self.assertNotEqual((root / hosted.SCOPE).read_text(), source)
        self.assertEqual((hosted.ROOT / hosted.SCOPE).read_text(), source)

    @patch.object(hosted.subprocess, 'run')
    def test_only_the_named_refutation_is_evidence(self, run):
        name, _, _, harness, failure = hosted.MUTATIONS[0]
        output = (f'Checking harness {harness}...\nCheck 1: assertion.1\n'
                  f' - Status: FAILURE\n - Description: {failure}\nVERIFICATION:- FAILED\n')
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            run.return_value = subprocess.CompletedProcess([], 1, output)
            with patch('builtins.print'):
                hosted.verify(root, root, name, harness, failure)
            for code, log in [(0, output), (137, output), (1, output.replace(harness, 'other')),
                              (1, output.replace(failure, 'other')), (1, output * 2),
                              (1, output + 'VERIFICATION:- SUCCESSFUL\n')]:
                run.return_value = subprocess.CompletedProcess([], code, log)
                with self.subTest(code=code, log=log), self.assertRaises(RuntimeError):
                    hosted.verify(root, root, name, harness, failure)
