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

    def test_inference_signatures_keep_uncertainty_and_legacy_counts(self):
        prefix = 'turn execution or persistence failed: hosted turn outcome unknown: '
        review = (' The request may have run. Check the conversation and workspace before '
                  'continuing. Do not repeat the request automatically.')
        link = 'The connection to the device running the model closed before a final reply arrived. Reconnect that device.'
        deadline = 'The device running the model did not reply in time (reply deadline expired). Reconnect that device.'
        dispatched = 'The model worker reported an error after the request was sent.'
        rows = [entry('502 Bad Gateway', prefix + reason + review) for reason in (link, deadline, dispatched)]
        rows.extend([
            entry('502', prefix + 'The device running the model stopped responding.'),
            entry('502', prefix + 'inference worker disconnected or silent: execution worker disconnected'),
            entry('502', prefix + 'hosted turn not replayable: inference already performed work: '
                  'hosted turn outcome unknown: worker failed after dispatch: hosted turn outcome unknown: '
                  'inference worker disconnected or silent: worker reply deadline expired: deadline has elapsed'),
            entry('502', prefix + 'private provider quoting ' + link + review),
            entry('502', prefix + 'private provider quoting inference worker disconnected'),
            entry('502', prefix + link + review + ' private detail'),
            entry('409', prefix + 'tool outcome unknown: execution worker disconnected'),
        ])
        report = summarize(rows, ledger=True)
        self.assertEqual(report['outcomes']['worker'], dict(
            lost_inference=5, unknown_turn=4, unknown_tool_disconnect=1))
        self.assertNotIn('private', json.dumps(report))

    def test_fixed_account_diagnoses_are_not_generic_logins_or_quota(self):
        plan = ("This model isn't available on your ChatGPT account. Run /refresh-model-list "
                "on the signed-in device, then use /model to choose a model listed for that login.")
        old_plan = "This model isn't available on your ChatGPT account. Use /model to choose an available model, then resend."
        renewal = 'Jcode could not refresh the selected serverless login. Check /login or choose another account with /model.'
        cooldown = ('The selected serverless account is cooling down. Check /account for limits '
                    'and reset times, or choose another login with /model.')
        rows = [entry('400 Bad Request', 'turn execution or persistence failed: ' + plan, 'openai'),
                entry('400', old_plan, 'openai'), entry('409', renewal, 'anthropic'),
                entry('409 Conflict', cooldown, 'worker'), entry('409', 'private quoting ' + renewal),
                entry('400', plan + ' private detail'), entry('409', plan), entry('502', renewal),
                entry('409', 'hosted turn not replayable: ' + renewal),
                entry('400', 'hosted turn outcome unknown: ' + plan),
                entry('409', 'tool outcome unknown: ' + cooldown)]
        report = summarize([b'gateway turn private-id/chat: ' + row for row in rows])
        self.assertEqual(report['outcomes']['openai'], dict(model_plan=2))
        self.assertEqual(report['outcomes']['anthropic'], dict(login_renewal_unavailable=1))
        self.assertEqual(report['outcomes']['worker'], dict(
            account_cooldown=1, other=5, unknown_turn=1, unknown_tool_other=1))
        self.assertEqual(report['turns'], 11)
        self.assertNotIn('private', json.dumps(report))

    def test_worker_model_access_is_not_a_plan_or_login_rejection(self):
        detail = ('The model does not exist or this login cannot use it. Run /refresh-model-list '
                  'and choose an available model with /model.')
        rows = [entry('400', detail),
                entry('400 Bad Request', 'turn execution or persistence failed: ' + detail),
                entry('400', detail, 'openai'), entry('409', detail),
                entry('400', 'private quote: ' + detail), entry('400', detail + ' private'),
                entry('400', 'hosted turn not replayable: ' + detail),
                entry('400', 'hosted turn outcome unknown: ' + detail)]
        report = summarize(rows, ledger=True)
        self.assertEqual(report['outcomes']['worker'], dict(model_id_or_access=2, other=4, unknown_turn=1))
        self.assertEqual(report['outcomes']['openai'], dict(other=1))
        self.assertNotIn('private', json.dumps(report))

    def test_selected_vault_quota_is_not_a_generic_provider_429(self):
        detail = 'selected serverless account has exhausted its usage quota'
        rows = [entry('429 Too Many Requests', 'turn execution or persistence failed: ' + detail, 'openai'),
                entry('429', detail, 'anthropic'), entry('429', detail),
                entry('409', detail, 'openai'), entry('429', 'private quote: ' + detail, 'openai'),
                entry('429', detail + ' private', 'openai'), entry('429', 'rate limit', 'openai'),
                entry('502', 'hosted turn not replayable: ' + detail, 'openai'),
                entry('429', 'tool outcome unknown: ' + detail, 'openai')]
        report = summarize([b'gateway turn private-id/chat: ' + row for row in rows])
        self.assertEqual(report, summarize(rows, ledger=True))
        self.assertEqual(report['outcomes']['openai'], dict(account_quota_exhausted=1, other=2,
                                                           rate_limited=3, unknown_tool_other=1))
        self.assertEqual(report['outcomes']['anthropic'], dict(account_quota_exhausted=1))
        self.assertEqual(report['outcomes']['worker'], dict(rate_limited=1))
        self.assertNotIn('private', json.dumps(report))

    def test_reservations_and_committed_stream_end_require_the_exact_route_and_stop(self):
        cost = ('OpenRouter cannot reserve the maximum cost of this request with the available credits. '
                'Shorten the prompt, lower JCODE_OPENROUTER_MAX_TOKENS, or choose a lower-cost model '
                'with /model.')
        reserve = ('OpenRouter rejected the output reservation. Lower JCODE_OPENROUTER_MAX_TOKENS, '
                   'check your provider credits, or choose a lower-cost model with /model.')
        prefix = 'turn execution or persistence failed: '
        stop = 'hosted turn not replayable: '
        eof = 'OpenAI HTTPS stream ended before message completion marker'
        rows = [entry('409 Conflict', prefix + cost), entry('409', reserve),
                entry('409', stop + cost), entry('502', cost), entry('409', 'quoted: ' + cost),
                entry('409', reserve + ' private detail'), entry('409', cost, 'anthropic'),
                entry('409', 'tool outcome unknown: ' + cost),
                entry('502 Bad Gateway', prefix + stop + eof, 'openai'),
                entry('502', stop + 'inference already performed work: ' + eof, 'openai'),
                entry('502', stop + eof), entry('409', stop + eof, 'openai'),
                entry('502', eof, 'openai'), entry('502', 'private: ' + stop + eof, 'openai'),
                entry('502', stop + 'hosted inference retries exhausted: ' + eof, 'openai'),
                entry('502', 'hosted turn outcome unknown: ' + stop + eof, 'openai')]
        report = summarize([b'gateway turn private-id/chat: ' + row for row in rows])
        self.assertEqual(report, summarize(rows, ledger=True))
        self.assertEqual(report['outcomes']['worker'], dict(openrouter_max_cost=1,
                         openrouter_output_reservation=1, other=5, unknown_tool_other=1))
        self.assertEqual(report['outcomes']['anthropic'], dict(other=1))
        self.assertEqual(report['outcomes']['openai'], dict(committed_openai_https_eof=2,
                                                           other=4, unknown_turn=1))
        self.assertEqual(report['invalid'], 0)
        self.assertEqual(report['turns'], len(rows))
        self.assertNotIn('private', json.dumps(report))

    def test_background_wait_is_not_a_second_device_promotion(self):
        prefix = ('turn execution or persistence failed: hosted turn outcome unknown: '
                  'hosted turn not replayable: tool outcome unknown: ')
        message = ('Task: [redacted] Status: unknown (no receipt). The original command output '
                   'was missing, clipped or incomplete. Check the workspace and logs on the original '
                   'device. Do not rerun it automatically. Verify the effects before repeating the tool.')
        report = summarize([entry('409 Conflict', prefix + message),
                            entry('409', prefix + 'Task: private-id\nStatus: unknown (no receipt).'),
                            entry('409', prefix + 'private quoting ' + message),
                            entry('409', prefix + 'Task: private-id Status: completed.')], ledger=True)
        self.assertEqual(report['outcomes']['worker'], dict(unknown_tool_no_receipt=2, unknown_tool_other=2))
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
