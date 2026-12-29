"""Aggregate one gateway generation's `journalctl -o cat` stream, or ledger JSONL.

Never combine the two sources: the same turn is recorded in both. Only emit
fixed labels and counts. Error strings are signatures, not evidence of cause
or permission to retry. No network access, session reads or model requests.
"""
import argparse
from collections import Counter, defaultdict
import json
import re
import sys


# Stripped, lower-case gateway text. Never use provider payloads, session IDs
# or model names as labels. In particular a generic post-dispatch error is
# not evidence that the inference connection was lost.
UNKNOWN = 'hosted turn outcome unknown: '
REVIEW = (' the request may have run. check the conversation and workspace before '
          'continuing. do not repeat the request automatically.')
INFERENCE_LOSSES = {
    UNKNOWN + 'the connection to the device running the model closed before a final reply arrived. '
              'reconnect that device.' + REVIEW,
    UNKNOWN + 'the device running the model did not reply in time (reply deadline expired). '
              'reconnect that device.' + REVIEW,
}
# These are complete gateway messages. An upstream quote, an unrecognized
# route, or a different HTTP status is not evidence of the same result.
OPENROUTER_COST = {
    ('openrouter cannot reserve the maximum cost of this request with the available credits. '
     'shorten the prompt, lower jcode_openrouter_max_tokens, or choose a lower-cost model '
     'with /model.'): 'openrouter_max_cost',
    ('openrouter rejected the output reservation. lower jcode_openrouter_max_tokens, '
     'check your provider credits, or choose a lower-cost model with /model.'): 'openrouter_output_reservation',
}
MODEL_ID_OR_ACCESS = ('the model does not exist or this login cannot use it. run /refresh-model-list '
                      'and choose an available model with /model.')
ACCOUNT_QUOTA = 'selected serverless account has exhausted its usage quota'
OPENAI_EOF = 'openai https stream ended before message completion marker'
COMMITTED_EOF = {
    'hosted turn not replayable: ' + OPENAI_EOF,
    'hosted turn not replayable: inference already performed work: ' + OPENAI_EOF,
}

ACCOUNT_MESSAGES = {
    ('400', "this model isn't available on your chatgpt account. use /model to choose an available "
            'model, then resend.'): 'model_plan',
    ('400', "this model isn't available on your chatgpt account. run /refresh-model-list on the "
            'signed-in device, then use /model to choose a model listed for that login.'): 'model_plan',
    ('409', 'jcode could not refresh the selected serverless login. check /login or choose another '
            'account with /model.'): 'login_renewal_unavailable',
    ('409', 'the selected serverless account is cooling down. check /account for limits and reset '
            'times, or choose another login with /model.'): 'account_cooldown',
}


def inference_loss(detail):
    if detail in INFERENCE_LOSSES:
        return True
    # Older agents/gateways preserve a nested sequence of stop markers.
    # Only unwrap known leading contexts, not arbitrary quoted prose.
    for prefix in (UNKNOWN, 'hosted turn not replayable: ', 'inference already performed work: ',
                   UNKNOWN, 'worker failed after dispatch: ', UNKNOWN):
        detail = detail.removeprefix(prefix)
    return detail.startswith(('device running the model stopped responding',
                              'the device running the model stopped responding',
                              'inference worker disconnected'))


def outcome(status, error, provider=None):
    if status.startswith('2'):
        return 'ok'
    # Never hide uncertain work under an accompanying login or quota hint.
    if 'tool outcome unknown' in error:
        if 'worker reply deadline expired' in error:
            return 'unknown_tool_deadline'
        if 'script lost a tool receipt' in error:
            return 'unknown_tool_script'
        if 'bash continued on the execution device after its timeout' in error:
            return 'unknown_tool_worker_promotion'
        if 'execution worker disconnected' in error:
            return 'unknown_tool_disconnect'
        # A later wait can report a missing receipt without proving why it
        # was lost. Never use the task ID as a label or infer a second launch.
        tool = error.partition('tool outcome unknown:')[2].lstrip()
        if re.match(r'task: \S+\s+status: unknown \(no receipt\)\.', tool):
            return 'unknown_tool_no_receipt'
        return 'unknown_tool_other'
    detail = error.strip().removeprefix('turn execution or persistence failed: ')
    if inference_loss(detail):
        return 'lost_inference'
    if 'hosted turn outcome unknown' in error:
        return 'unknown_turn'
    if 'turn explicitly cancelled' in error:
        return 'explicit_cancel'
    if provider == 'worker' and status[:3] == '409' and detail in OPENROUTER_COST:
        return OPENROUTER_COST[detail]
    if provider == 'openai' and status[:3] == '502' and detail in COMMITTED_EOF:
        return 'committed_openai_https_eof'
    if provider == 'worker' and status[:3] == '400' and detail == MODEL_ID_OR_ACCESS:
        return 'model_id_or_access'
    if provider in ('openai', 'anthropic') and status[:3] == '429' and detail == ACCOUNT_QUOTA:
        return 'account_quota_exhausted'
    account = ACCOUNT_MESSAGES.get((status[:3], detail))
    if account:
        return account
    if 'provider rejected this login and jcode could not refresh it' in error:
        return 'rejected_login'
    if 'this organization blocks claude oauth sign-in' in error:
        return 'organization_policy'
    if status.startswith('429') or 'model provider rate limited' in error:
        return 'rate_limited'
    if 'serverless session hours exhausted' in error:
        return 'hours_exhausted'
    return 'other'


def summarize(lines, ledger=False):
    providers = defaultdict(Counter)
    statuses = Counter()
    invalid = 0
    for line in lines:
        if not ledger:
            if not line.startswith(b'gateway turn '):
                continue
            line = line.partition(b': ')[2]
        try:
            row = json.loads(line)
            provider, status = row['provider'], row['status']
            error = row.get('error')
            if error is None:
                error = ''
            if not all(isinstance(v, str) for v in (provider, status, error)):
                raise ValueError
            if not re.fullmatch(r'[1-5][0-9]{2}(?: .*)?', status):
                raise ValueError
        except (ValueError, TypeError, KeyError, RecursionError):
            invalid += 1
            continue
        if provider not in ('openai', 'anthropic', 'worker'):
            provider = 'other'
        statuses[status[:3]] += 1
        providers[provider][outcome(status, error.lower(), provider)] += 1
    return dict(turns=sum(statuses.values()), invalid=invalid, statuses=statuses, outcomes=providers)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--ledger', action='store_true', help='read raw TurnLogEntry JSONL instead of journal lines')
    report = summarize(sys.stdin.buffer, parser.parse_args().ledger)
    print(json.dumps(report, sort_keys=True))
    if not report['turns'] or report['invalid']:
        sys.exit(1)  # Missing evidence is not a clean window.
