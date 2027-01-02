"""The checker must distinguish contract refutations from a broken tool."""

from subprocess import CompletedProcess
import unittest

import verify


class ProofTests(unittest.TestCase):
    def test_required_controls_mutate_only_one_definition(self):
        self.assertCountEqual(verify.FAULTS, [
            'foreign-inference', 'wrong-inference', 'parallel-inference', 'expired-inference',
            'stale-ack', 'future-ack', 'duplicate-event',
            'unscoped-write', 'wrong-owner', 'name-not-pin', 'implicit-device',
            'omit-turn', 'old-snapshot', 'public-guest', 'untrusted-source',
            'wrong-address', 'old-command', 'stale-liveness',
            'unbound-search', 'foreign-search', 'stale-search', 'ambient-search',
            'late-refresh', 'unverified-renewal',
            'wrong-predecessor', 'wrong-chat', 'wrong-job', 'stale-claim',
            'expired-successor', 'repeated-claim', 'late-claim',
        ])
        for module, symbol, old, new, goal in verify.FAULTS.values():
            text = (verify.HERE / f'{module}.form').read_text()
            changed = verify.mutate(text, symbol, old, new)
            self.assertNotEqual(text, changed)
            self.assertIn(f'theorem {goal} ', text)
            self.assertEqual(text[text.index('theorem ' + goal):],
                             changed[changed.index('theorem ' + goal):])
            with self.assertRaises(RuntimeError):
                verify.mutate(text + text, symbol, old, new)

    def test_inventory_rejects_missing_duplicate_and_incomplete_logs(self):
        output = ''.join(f'checked ws_{name} by term\n' for name in verify.THEOREMS)
        verify.require_proofs(CompletedProcess([], 0, output, ''))
        for code, lines in [(1, output), (0, output * 2), (0, ''),
                            (0, output.replace('checked ws_upload ', 'checked ws_first '))]:
            with self.assertRaises(RuntimeError):
                verify.require_proofs(CompletedProcess([], code, lines, ''))

    def test_only_the_expected_refutation_counts(self):
        error = 'Workspace.form:21: declaration ws_laptop failed type checking\n'

        def check(code, diagnostic):
            verify.require_refutation(CompletedProcess([], code, '', diagnostic), 'Workspace', 'ws_laptop')

        check(1, error)
        for code, diagnostic in [(0, error), (137, error), (1, error * 2), (1, 'parse error'),
                                 (1, error.replace('ws_laptop', 'ws_upload')),
                                 (1, error.replace('Workspace', 'Registry'))]:
            with self.assertRaises(RuntimeError):
                check(code, diagnostic)
