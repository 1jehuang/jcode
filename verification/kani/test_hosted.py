"""Fast checks on source mutation and proof evidence, without invoking Kani."""
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import hosted


class HostedProofTests(unittest.TestCase):
    def test_controls_change_only_the_expected_site_not_the_harness(self):
        originals = {p: (hosted.ROOT / p).read_text() for p in (hosted.SCOPE, hosted.ACCESS)}
        proof = (hosted.ROOT / hosted.HARNESS).read_text()
        oracle = hosted.HARNESS.with_name('form_gates.rs')
        for name, site, old, new, harness, failure in hosted.MUTATIONS:
            with self.subTest(name=name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                source = originals[site]
                hosted.make_mutant(root, site, old, new)
                self.assertIn(harness, hosted.HARNESSES)
                self.assertIn(f'fn {harness}()', proof)
                self.assertIn(f'"{failure}"', proof)
                self.assertEqual((root / hosted.HARNESS).read_text(), proof)
                self.assertEqual((root / oracle).read_bytes(), (hosted.ROOT / oracle).read_bytes())
                self.assertEqual((root / site).read_text(), source.replace(old, new, 1))
                self.assertNotEqual((root / site).read_text(), source)
                for other in originals.keys() - {site}:
                    self.assertEqual((root / other).read_text(), originals[other])
        for path, original in originals.items():
            self.assertEqual((hosted.ROOT / path).read_text(), original)

    @patch.object(hosted, 'verify')
    @patch.object(hosted.subprocess, 'check_output')
    def test_workspace_gate_runs_every_access_proof_and_control(self, version, verify):
        version.return_value = f'Kani Rust Verifier {hosted.KANI_VERSION} (standalone)'
        with tempfile.TemporaryDirectory() as tmp:
            hosted.run(Path(tmp), workspace_only=True)
        names = [call.args[2] for call in verify.call_args_list]
        # Keep this list independent of the runner: dropping a control from
        # MUTATIONS must fail the gate, not silently lower its expectations.
        self.assertCountEqual(names, [
            hosted.TURN, hosted.FRAME, hosted.ACCOUNT, hosted.DEVICE, hosted.SOURCE, hosted.GIT,
            hosted.RENEW, 'renew-lapsed', 'renew-foreign', 'renew-overflow',
            'foreign-turn', 'foreign-frame', 'legacy-turn-upgrade', 'legacy-frame-upgrade',
            'unverified-account', 'different-turn', 'missing-env', 'expired-grant',
            'disconnected-device', 'wrong-guest-tenant', 'wrong-guest-session', 'closed-turn',
            'untrusted-peer', 'bearer-only', 'replaced-command',
        ])

    @patch.object(hosted.subprocess, 'run')
    def test_only_the_named_refutation_is_evidence(self, run):
        name, _, _, _, harness, failure = hosted.MUTATIONS[0]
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
