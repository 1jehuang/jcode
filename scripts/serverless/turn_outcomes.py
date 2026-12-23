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


def outcome(status, error):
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
        return 'unknown_tool_other'
    if 'device running the model stopped responding' in error or 'inference worker disconnected' in error:
        return 'lost_inference'
    if 'hosted turn outcome unknown' in error:
        return 'unknown_turn'
    if 'turn explicitly cancelled' in error:
        return 'explicit_cancel'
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
        providers[provider][outcome(status, error.lower())] += 1
    return dict(turns=sum(statuses.values()), invalid=invalid, statuses=statuses, outcomes=providers)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--ledger', action='store_true', help='read raw TurnLogEntry JSONL instead of journal lines')
    report = summarize(sys.stdin.buffer, parser.parse_args().ledger)
    print(json.dumps(report, sort_keys=True))
    if not report['turns'] or report['invalid']:
        sys.exit(1)  # Missing evidence is not a clean window.
