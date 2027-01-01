#!/usr/bin/env python3
"""Real CLI, gateway, worker and provider transports. Only external HTTP APIs are fixtures."""
import argparse
import http.server
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import tempfile
import threading
import urllib.request

SEARCH_QUERY = 'cobaltfern'


def seed_search(root):
    # Both tenants have the same session ID. Only /v1/me's account should match.
    for tenant, marker in (('canary', 'OWNER_HIT'), ('other', 'FOREIGN_HIT')):
        sessions = root / 'store/tenants' / tenant / 'sessions'
        sessions.mkdir(parents=True)
        turn = dict(prompt='Name the sample.', response=f'{SEARCH_QUERY} {marker}')
        (sessions / 'session_shared.json').write_text(json.dumps(dict(turns=[turn])))

    # Local search also reads Jcode snapshots and JCODE_HOME-redirected external sessions.
    local = root / 'host/.jcode/sessions/session_local.json'
    local.parent.mkdir(parents=True)
    stamp = '2026-01-01T00:00:00Z'
    message = dict(id='sample', role='user', content=[dict(type='text', text=f'{SEARCH_QUERY} HOST_HIT')])
    local.write_text(json.dumps(dict(id=local.stem, created_at=stamp, updated_at=stamp, messages=[message])))
    external = root / 'host/.jcode/external/.codex/sessions/sample.jsonl'
    external.parent.mkdir(parents=True)
    external.write_text(json.dumps(dict(id='external')) + '\n' + json.dumps(
        dict(type='message', role='user', content=f'{SEARCH_QUERY} EXTERNAL_HIT')) + '\n')


class APIs(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, body, mime='application/json'):
        self.send_response(200)
        self.send_header('Content-Type', mime)
        self.end_headers()
        self.wfile.write(body.encode())

    def do_GET(self):
        if self.path == '/v1/me':
            self.reply(json.dumps(dict(account_id='canary', email='test@example.com',
                                       tier='plus', status='active', serverless=dict(limit_seconds=3600))))
        else:
            self.reply('{"models":[]}')

    def do_POST(self):
        body = self.rfile.read(int(self.headers['Content-Length']))
        if self.path == '/v1/chat/completions' and self.headers.get('Authorization') == 'Bearer ' + key:
            calls.append(json.loads(body))
            self.reply('data: {"choices":[{"delta":{"content":"ROUTER_OK"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n', 'text/event-stream')
            return
        if ':streamGenerateContent' not in self.path or self.headers.get('x-goog-api-key') != key:
            self.send_error(400)
            return
        calls.append(json.loads(body))
        if len(calls) == 1 and apis.cut:
            # The provider already received the prompt. Finish while offline.
            apis.cut.interrupt()
        if len(calls) == 1:
            part = {'functionCall': {'name': 'read', 'args': {'file_path': 'proof.txt', 'intent': 'read proof'}}}
        elif len(calls) == 2:
            part = {'functionCall': {'name': 'conversation_search',
                                     'args': {'query': 'proof.txt', 'stats': True, 'intent': 'check turn history'}}}
        elif len(calls) == 3:
            part = {'functionCall': {'name': 'env', 'args': {'action': 'status', 'intent': 'check worker status'}}}
        elif len(calls) == 4:
            part = {'functionCall': {'name': 'session_search',
                                     'args': {'query': SEARCH_QUERY, 'intent': 'recall a past session'}}}
        else:
            part = {'text': 'CANARY_OK'}
        event = dict(candidates=[dict(content=dict(role='model', parts=[part]), finishReason='STOP')],
                     usageMetadata=dict(promptTokenCount=12, candidatesTokenCount=5))
        self.reply('data: ' + json.dumps(event) + '\n\n', 'text/event-stream')


def run(root, binary, expected_revision=None, client_binary=None, disconnect=False, outage=0):
    client_binary = client_binary or binary
    apis.cut = None
    base = f'http://127.0.0.1:{apis.server_port}'
    (root / 'tmp').mkdir(mode=0o700)

    def isolated(name):
        home = root / name
        home.mkdir()
        return dict(PATH=os.defpath, HOME=str(home), JCODE_HOME=str(home / '.jcode'), TMPDIR=str(root / 'tmp'),
                    JCODE_TEST_SESSION='1', JCODE_NO_TELEMETRY='1', HTTPS_PROXY='http://127.0.0.1:1', NO_PROXY='127.0.0.1', JCODE_API_BASE=base + '/v1', JCODE_SOCKET=str(home / 'sock'))

    if expected_revision is not None:
        version = subprocess.check_output([binary, '--no-selfdev', '--no-update', '--version'],
                                          env=isolated('version'), cwd=root, text=True, timeout=10).strip()
        if 'dirty' in version or not version.endswith(f'({expected_revision})'):
            raise SystemExit(f'Refusing gateway: expected clean revision {expected_revision}, got {version!r}')
        print('Verified gateway revision:', expected_revision)

    admin = secrets.token_hex(24)
    env = dict(isolated('host'), JCODE_PROXY_SIGNING_KEY=secrets.token_hex(32), JCODE_ADMIN_TOKEN=admin)
    # CLI discovery alone must not outrank a configured worker credential.
    agy = root / "agy"
    agy.write_text("#!/bin/sh\nexit 1\n")
    agy.chmod(0o700)
    client = dict(isolated('client'), JCODE_API_KEY='test-account-token',
                  GEMINI_API_KEY=key, GEMINI_API_ENDPOINT=base, JCODE_ANTIGRAVITY_CLI=str(agy))
    proof = secrets.token_hex(12)
    (root / 'client/proof.txt').write_text(proof)
    seed_search(root)
    gateway = subprocess.Popen([binary, 'server', 'serverless-gateway', '--bind', '127.0.0.1:0',
                                '--storage-root', root / 'store', '--auth-proxy', 'http://127.0.0.1:1'],
                               cwd=root / 'host', env=env, stderr=subprocess.PIPE, text=True)
    try:
        for line in gateway.stderr:
            match = re.search(r'listening on (127\.0\.0\.1:\d+)', line)
            if match:
                url = 'http://' + match[1]
                break
        else:
            raise RuntimeError('gateway failed to start')
        if disconnect:
            from serverless.inference_cut import CutWorker
            apis.cut = CutWorker(('127.0.0.1', int(match[1].split(':')[1])), outage)
        client_url = apis.cut.url if apis.cut else url
        result = subprocess.run([client_binary, '--serverless', '--serverless-url', client_url, 'run',
                                 'Read proof.txt using the read tool and then confirm.'],
                                env=client, cwd=root / 'client', capture_output=True, text=True, timeout=50)
        request = urllib.request.Request(url + '/v1/admin/status', headers={'X-Jcode-Admin-Token': admin})
        status = json.load(urllib.request.urlopen(request, timeout=5))
        print('CLI exit', result.returncode, 'Gemini requests', len(calls), 'gateway turns', status['recent_turns'])
        assert result.returncode == 0 and 'CANARY_OK' in result.stdout, (result.stdout, result.stderr)
        assert len(calls) == 5 and proof in json.dumps(calls[1]), str(calls[-1].get('contents'))[-500:]
        # Check the tool receipt, not the question already in the request.
        history = [p['functionResponse'] for message in calls[2]['contents'] for p in message['parts']
                   if p.get('functionResponse', {}).get('name') == 'conversation_search']
        assert len(history) == 1, 'no conversation search receipt on the hosted turn'
        receipt = json.dumps(history[0]['response'])
        assert 'Read proof.txt using the read tool' in receipt and 'Turn ' in receipt, receipt[:400]
        assert re.search(r'Active messages in context: [1-9]\d*', receipt), receipt[:400]
        checks = [p['functionResponse'] for message in calls[3]['contents'] for p in message['parts']
                  if p.get('functionResponse', {}).get('name') == 'env']
        assert len(checks) == 1, 'no worker status receipt on the hosted turn'
        report = json.dumps(checks[0]['response'])
        assert all(label in report for label in ('(active): online', 'Jcode link', 'CPU:', 'RAM:', 'Disk:')), report[:400]
        assert re.search(r'[1-9]\d*/\d+ replies', report), report[:400]
        assert not any(s in report for s in (proof, 'proof.txt', str(root))), 'worker status leaked workspace data'
        searches = [p['functionResponse'] for message in calls[4]['contents'] for p in message['parts']
                    if p.get('functionResponse', {}).get('name') == 'session_search']
        assert len(searches) == 1, 'expected one session_search receipt on the hosted turn'
        search = searches[0]['response']
        assert 'OWNER_HIT' in search.get('content', ''), 'missing owner session_search result'
        for marker in ('FOREIGN_HIT', 'HOST_HIT', 'EXTERNAL_HIT'):
            assert marker not in json.dumps(search), f'unscoped session_search result: {marker}'
        logs = [p.read_bytes() for p in (root / 'host/.jcode/logs').glob('jcode-*.log')]
        assert logs, 'no gateway log to check for hidden restore failures'
        for marker in (b'Failed to restore session model', b'failed to load session history'):
            assert not any(marker in data for data in logs), marker
        assert status['recent_turns'][0]['ok'] and status['recent_turns'][0]['provider'] == 'worker'
        assert not any(key.encode() in p.read_bytes() for p in (root / 'store').rglob('*') if p.is_file())
        print('PASS: automatic Gemini selection, remote agent, worker file read, scoped history, '
              'env status, tenant session search, streamed answer')
        if apis.cut:
            assert apis.cut.repairs == 1, 'expected one exact turn repair'
            if outage:
                assert apis.cut.rejected > 0, 'outage did not exercise transient worker rejection'
                print('Worker outage (s)', outage, 'transient upgrade rejections', apis.cut.rejected)
            ledger, = (root / 'store/tenants/canary/inference').glob('*.json')
            saved = json.loads(ledger.read_bytes())
            assert saved['dispatched'] == saved['finished'] == len(calls)
            assert not saved['pending'] and not saved['interrupted'] and saved['reattachments'] == 1
            assert not any(s in ledger.read_text() for s in [proof, 'proof.txt', key])
            print('PASS: interrupted worker, authenticated rejoin, one provider dispatch per round')
        calls.clear()
        router = dict(isolated('router'), JCODE_API_KEY='test-account-token',
                      JCODE_OPENAI_COMPAT_API_BASE=base + '/v1', JCODE_OPENAI_COMPAT_API_KEY_NAME='CANARY_API_KEY', CANARY_API_KEY=key)
        result = subprocess.run([client_binary, '--serverless', '--serverless-url', url, 'run',
                                 '--provider', 'openai-compatible', '--model', 'canary-model', 'Confirm this turn.'],
                                env=router, cwd=root / 'router', capture_output=True, text=True, timeout=40)
        assert result.returncode == 0 and 'ROUTER_OK' in result.stdout, (result.stdout, result.stderr)
        assert len(calls) == 1 and calls[0]['model'] == 'canary-model'
        status = json.load(urllib.request.urlopen(request, timeout=5))
        assert len(status['recent_turns']) == 2 and all(t['ok'] for t in status['recent_turns'])
        print('PASS: explicit OpenAI-compatible model, separate client, second gateway turn')
    finally:
        if apis.cut:
            apis.cut.close()
        gateway.terminate()
        gateway.wait(timeout=5)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('--expected-revision', help='Exact short Git hash expected in --version')
    parser.add_argument('--disconnect-worker', action='store_true', help='Cut the worker after the provider accepts the request')
    parser.add_argument('--worker-outage-seconds', type=int, default=0, metavar='N',
                        help='With --disconnect-worker, refuse worker upgrades for N seconds (1-28)')
    parser.add_argument('--client-binary', type=Path, help='Run a different CLI generation against this gateway')
    args = parser.parse_args()
    if not 0 <= args.worker_outage_seconds <= 28 or (args.worker_outage_seconds and not args.disconnect_worker):
        parser.error('Use --disconnect-worker with a worker outage of up to 28 seconds')
    if not __debug__:
        parser.error('Canary checks require Python assertions. Remove -O or PYTHONOPTIMIZE.')
    if args.expected_revision is not None and not re.fullmatch('[0-9a-f]{7,40}', args.expected_revision):
        parser.error('Expected a lowercase Git revision')
    key = 'fake-gemini-' + secrets.token_hex(18)
    calls = []
    with http.server.ThreadingHTTPServer(('127.0.0.1', 0), APIs) as apis, tempfile.TemporaryDirectory() as tmp:
        threading.Thread(target=apis.serve_forever, daemon=True).start()
        run(Path(tmp), args.binary.resolve(strict=True), args.expected_revision,
            args.client_binary.resolve(strict=True) if args.client_binary else None,
            args.disconnect_worker, args.worker_outage_seconds)
