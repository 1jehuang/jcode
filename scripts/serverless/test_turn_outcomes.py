import json
from pathlib import Path
import subprocess
import sys
import unittest

from turn_outcomes import summarize


def entry(status, error=None, provider='worker'):
    return json.dumps(dict(provider=provider, status=status, error=error,
                           served_account='private-account')).encode() + b'\n'


class TurnOutcomes(unittest.TestCase):
    def test_terminal_conflicts_are_not_all_retryable_or_login_failures(self):
        errors = [
            'Hosted turn not replayable: tool outcome unknown: Bash continued on the execution device after its timeout. No final receipt reached this runtime.',
            'Tool outcome unknown: execution worker disconnected. A dispatched tool may have run.',
            'This organization blocks Claude OAuth sign-in. Ask your administrator to allow it.',
            'The provider rejected this login and Jcode could not refresh it.',
        ]
        report = summarize([entry('409 Conflict', error) for error in errors], ledger=True)
        self.assertEqual(report['outcomes']['worker'], dict(unknown_tool_worker_promotion=1,
                                                           unknown_tool_disconnect=1,
                                                           organization_policy=1, rejected_login=1))

    def test_journal_and_ledger_have_the_same_counts_without_identifiers(self):
        rows = [entry('200 OK'), entry('409 Conflict', 'Turn explicitly cancelled'),
                entry('409 Conflict', 'Tool outcome unknown: worker reply deadline expired'),
                entry('409 Conflict', 'Tool outcome unknown: Script lost a tool receipt'),
                entry('409 Conflict', 'Tool outcome unknown: turn explicitly cancelled'),
                entry('502 Bad Gateway', 'The device running the model stopped responding'),
                entry('409 Conflict', 'The provider rejected this login and Jcode could not refresh it.', 'anthropic'),
                entry('429 private-status', 'private-error', 'private-provider')]
        report = summarize([b'gateway turn private-id/chat: ' + row for row in rows] + [b'other event'])
        self.assertEqual(report, summarize(rows, ledger=True))
        self.assertEqual(report['turns'], 8)
        self.assertEqual(report['invalid'], 0)
        self.assertEqual(report['statuses']['409'], 5)
        self.assertEqual(report['outcomes']['worker'], dict(ok=1, explicit_cancel=1, unknown_tool_deadline=1,
                                                           unknown_tool_script=1, unknown_tool_other=1, lost_inference=1))
        self.assertEqual(report['outcomes']['anthropic'], dict(rejected_login=1))
        self.assertEqual(report['outcomes']['other'], dict(rate_limited=1))
        self.assertNotIn('private', json.dumps(report))

    def test_empty_or_partial_window_is_not_a_pass(self):
        script = Path(__file__).with_name('turn_outcomes.py')
        for payload in [b'', b'gateway turn private: {', b'gateway turn private: []',
                        b'gateway turn private: ' + entry('409 Conflict', []),
                        b'gateway turn private: ' + entry('private-status')]:
            result = subprocess.run([sys.executable, '-I', script], input=payload, capture_output=True)
            self.assertEqual(result.returncode, 1)
            self.assertEqual(json.loads(result.stdout)['invalid'], int(bool(payload)))
            self.assertNotIn(b'private', result.stdout + result.stderr)


if __name__ == '__main__':
    unittest.main()
