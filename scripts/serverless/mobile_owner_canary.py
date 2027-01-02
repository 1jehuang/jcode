#!/usr/bin/env python3
"""Linux Direct Cloud roll rehearsal with real gateways and an isolated, held model.

    python3 mobile_owner_canary.py NEW NEW_REV --previous OLD OLD_REV [--round-trip]

Supply trusted binaries and their clean short Git revisions. Requires OpenSSL 3+
for a throwaway test certificate. No system trust changes, DNS setup, provider
credentials, external forwarding or running services are needed. Passing the
pre-fix binary for both roles reproduces the lost-running-turn regression.
"""
import argparse
from contextlib import ExitStack, closing
import http.client
import http.server
import json
import os
from pathlib import Path
import re
import secrets
import select
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import uuid

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from serverless_inference_canary import APIs

PROMPT, FIRST = 'CANARY_BEGIN', 'CANARY_WORKING'
FOLLOW, FINAL = 'CANARY_FOLLOW_UP', 'CANARY_FINISHED'
CLOUD = '/v1/mobile/cloud'


def listener_pin(pid, addr):
    """Pin only our child, using the same Linux listener identity as the gateway."""
    proc = Path(f'/proc/{pid}')
    start = (proc / 'stat').read_text().rsplit(')', 1)[1].split()[19]
    port = int(addr.split(':')[1])
    rows = (line.split() for line in (proc / 'net/tcp').read_text().splitlines()[1:])
    inode, = [row[9] for row in rows if row[1] == f'0100007F:{port:04X}' and row[3] == '0A']
    for fd in (proc / 'fd').iterdir():
        try:
            if os.readlink(fd) == f'socket:[{inode}]':
                return f'{pid}:{start}:{port}:{fd.name}:{inode}'
        except FileNotFoundError:
            continue  # An unrelated short-lived connection closed during enumeration.
    raise AssertionError('predecessor does not hold the advertised listener')


class Fixture(APIs):
    """Local /me, vault metadata and a single synthetic tenant-native Messages API."""
    def do_GET(self):
        test = self.server.test
        if self.path == '/v1/me':
            assert self.headers.get('Authorization') == 'Bearer ' + test.account
            test.verifications += 1
            return super().do_GET()
        if self.path == '/v1/vault/summary':
            return self.reply('{"tenants":[]}')
        if not self.path.startswith('/v1/vault/'):
            self.send_error(404)
            return
        assert self.headers.get('X-Jcode-Tenant-Grant')
        if self.path == '/v1/vault/providers':
            return self.reply('{"providers":["anthropic"]}')
        if self.path == '/v1/vault/routing':
            route = dict(slot='anthropic', provider='anthropic', account_key='anthropic-api',
                         priority=1, auto_switch=False)
            routing = dict(version=1, failover_enabled=False, routes=[route])
            return self.reply(json.dumps(dict(routing_revision=1, routing=routing)))
        if self.path == '/v1/vault/credential' and self.headers.get('X-Jcode-Provider') == 'anthropic':
            return self.reply(json.dumps(dict(secret=test.key, routing_revision=1)))
        self.send_error(404)

    def do_CONNECT(self):
        # The tenant-native client ignores host endpoint overrides. Terminate
        # its HTTPS request here, never open a connection to the requested host.
        if self.path != 'api.anthropic.com:443':
            self.send_error(403)
            return
        self.send_response(200)
        self.end_headers()
        with self.server.test.tls.wrap_socket(self.connection, server_side=True) as sock:
            Fixture(sock, self.client_address, self.server)

    def do_POST(self):
        test = self.server.test
        try:
            assert isinstance(self.connection, ssl.SSLSocket) and self.path == '/v1/messages'
            assert self.headers.get('x-api-key') == test.key
            messages = json.loads(self.rfile.read(int(self.headers['Content-Length'])))['messages']
            test.calls.append(messages)
            index = len(test.calls) - 1
            assert index < len(test.started), 'duplicate model dispatch'
            # Each inference must continue the previous one, not replay its prompt.
            expected = test.transcript[:2 * index + 1]
            assert [m['role'] for m in messages] == [m['role'] for m in expected]
            assert all(json.dumps(m['content']).count(e['content']) == 1 for m, e in zip(messages, expected))
            self.send_response(200)
            self.send_header('Content-Type', 'text/event-stream')
            self.end_headers()
            delta = dict(index=0, delta=dict(type='text_delta', text=test.transcript[len(expected)]['content']))
            self.wfile.write(f'event: content_block_delta\ndata: {json.dumps(delta)}\n\n'.encode())
            self.wfile.flush()
            test.started[index].set()
            assert test.release[index].wait(45), 'model gate timed out'
            self.wfile.write(b'event: message_delta\ndata: {"delta":{"stop_reason":"end_turn"}}\n\n'
                             b'event: message_stop\ndata: {}\n\n')
        except Exception as error:
            test.errors.append(error)
            self.close_connection = True


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()


class Canary:
    def __init__(self, stack, root, round_trip=False):
        self.stack, self.root, self.store = stack, root, root / 'store'
        self.admin, self.signer, self.key, self.account = (secrets.token_hex(32) for _ in range(4))
        self.transcript = [dict(role='user', content=PROMPT), dict(role='assistant', content=FIRST),
                           dict(role='user', content=FOLLOW)]
        if round_trip:
            self.transcript.extend([dict(role='assistant', content='CANARY_SECOND_REPLY'),
                                    dict(role='user', content='CANARY_LAST_REQUEST')])
        self.transcript.append(dict(role='assistant', content=FINAL))
        self.started = [threading.Event() for _ in self.transcript[::2]]
        self.release = [threading.Event() for _ in self.started]
        self.verifications, self.calls, self.errors = 0, [], []
        server = stack.enter_context(http.server.ThreadingHTTPServer(('127.0.0.1', 0), Fixture))
        server.test = self
        self.base = f'http://127.0.0.1:{server.server_port}'
        self.cert, key = root / 'model.crt', root / 'model.key'
        subprocess.run(['openssl', 'req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1',
                        '-noenc', '-days', '1', '-subj', '/CN=api.anthropic.com',
                        '-addext', 'subjectAltName=DNS:api.anthropic.com', '-addext', 'basicConstraints=critical,CA:FALSE',
                        '-out', self.cert, '-keyout', key], cwd=root, env=dict(PATH=os.defpath, HOME=str(root),
                        TMPDIR=str(root)), check=True, timeout=10, stdin=subprocess.DEVNULL, stderr=subprocess.PIPE)
        self.tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        self.tls.load_cert_chain(self.cert, key)
        threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True).start()
        stack.callback(server.shutdown)

    def gateway(self, name, binary, revision, peers=None):
        binary = Path(binary).resolve(strict=True)
        home = self.root / name
        home.mkdir()
        env = dict(PATH=os.defpath, HOME=str(home), TMPDIR=str(self.root), JCODE_HOME=str(home / '.jcode'),
                   JCODE_SOCKET=str(home / 'sock'), JCODE_TEST_SESSION='1', JCODE_NO_TELEMETRY='1',
                   JCODE_API_BASE=self.base + '/v1', JCODE_PROXY_SIGNING_KEY=self.signer,
                   HTTPS_PROXY=self.base, HTTP_PROXY=self.base, ALL_PROXY=self.base, NO_PROXY='127.0.0.1',
                   SSL_CERT_FILE=str(self.cert), JCODE_NO_AUTO_UPDATE='1', JCODE_ADMIN_TOKEN=self.admin,
                   JCODE_SERVERLESS_RECOVER_INFLIGHT='0')
        if peers:
            env['JCODE_SERVERLESS_PHONE_PEERS'] = peers
        command = [binary, '--no-update', '--no-selfdev']
        version = subprocess.check_output(command + ['--version'], env=env, cwd=home, text=True, timeout=10).strip()
        assert 'dirty' not in version and version.endswith(f'({revision})'), (name, version, revision)
        command += ['server', 'serverless-gateway', '--bind', '127.0.0.1:0', '--storage-root', self.store,
                    '--auth-proxy', self.base]
        proc = self.stack.enter_context(subprocess.Popen(command, env=env, cwd=home, stdin=subprocess.DEVNULL,
                                                        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, bufsize=0))
        self.stack.callback(stop, proc)
        deadline = time.monotonic() + 12
        while (left := deadline - time.monotonic()) > 0 and select.select([proc.stderr], [], [], left)[0]:
            line = proc.stderr.readline()
            if not line:
                break
            match = re.search(rb'listening on (127\.0\.0\.1:\d+)', line)
            if match:
                addr = match[1].decode()
                assert Path(f'/proc/{proc.pid}/exe').samefile(binary)
                print(f'{name}: {version} listening on {addr}', flush=True)
                return addr, proc.pid
        raise RuntimeError(f'{name} gateway failed to start, exit={proc.poll()}')

    def request(self, addr, path, body=None, expected=(200,)):
        headers = {'Content-Type': 'application/json'}
        if path.startswith('/v1/admin/'):
            headers['X-Jcode-Admin-Token'] = self.admin
        elif path != '/v1/auth/exchange':
            headers['X-Jcode-Tenant-Grant'] = self.grant
        stream = path == '/v1/mobile/turn'
        if stream:
            headers.update({'Authorization': 'Bearer ' + self.account, 'X-Jcode-Turn-Id': self.turn,
                            'X-Jcode-Stream-Turn': '1'})
        with closing(http.client.HTTPConnection(addr, timeout=10)) as conn:
            payload = body if body is None or isinstance(body, bytes) else json.dumps(body)
            conn.request('POST' if body is not None else 'GET', path, payload, headers)
            with conn.getresponse() as response:
                assert response.status in expected, (path, response.status, expected)
                if stream:
                    assert response.getheader('Content-Type').startswith('text/event-stream')
                    assert self.started[0].wait(10), ('owner never reached the model fixture', self.errors)
                    return  # Simulate a lost phone stream while the model is held.
                return response.status, json.load(response)

    def cloud(self, addr, req):
        return self.request(addr, CLOUD, dict(req=req, session_id=self.session))[1]

    def running(self, addr):
        attached = self.cloud(addr, 'attach_session')
        history = self.cloud(addr, 'get_history')
        session = attached['event']['session']
        assert attached['event']['ev'] == 'attached' and session['session_id'] == self.session
        assert history['event']['ev'] == 'history' and history['event']['session_id'] == self.session
        for name, reply in [('AttachSession', attached), ('GetHistory', history)]:
            clock = (reply.get('active_turn_id'), reply.get('active_turn_started_at_ms'))
            assert session['status'] == 'running' and clock == (self.turn, self.start_ms), (
                name, addr, session['status'], clock, 'expected running', self.turn, self.start_ms)

    def result(self, addr, terminal=False):
        deadline = time.monotonic() + 10
        while True:
            code, data = self.request(addr, self.path + '/result', expected=(200, 202) if terminal else (202,))
            if code == 200 or (not terminal and data.get('text') == FIRST):
                return data
            assert time.monotonic() < deadline, ('missing terminal reply' if terminal else 'missing live text', self.errors)
            time.sleep(0.02)

    def status(self, addr, *, total, active, draining):
        _, state = self.request(addr, '/v1/admin/status')
        observed = (state['total_turns'], state['active_turns'], state['failed_turns'],
                    state['resumed_on_boot'], state['draining'])
        expected = (total, active, 0, 0, draining)
        assert observed == expected, (addr, 'unexpected turn counts or drain state', observed, expected)

    def completed(self, addr):
        saved = self.cloud(addr, 'get_history')
        assert 'active_turn_id' not in saved and 'active_turn_started_at_ms' not in saved
        assert saved['event']['messages'] == self.transcript
        assert len(self.calls) == len(self.started) and not self.errors, self.errors

    def run(self, args):
        owner, pid = self.gateway('owner', *args.previous)
        pin = listener_pin(pid, owner)
        _, auth = self.request(owner, '/v1/auth/exchange', dict(account_token=self.account, provider='anthropic'))
        assert auth['tenant_id'] == 'canary' and auth['provider'] == 'anthropic'
        self.grant = auth['grant']
        create = dict(req='create_session')
        if args.round_trip:
            create['working_dir'] = '/home/jcode/project'
        _, created = self.request(owner, CLOUD, create)
        self.session = created['event']['session']['session_id']
        assert self.session.startswith('session_exec-') and created['provider'] == 'anthropic'
        self.turn = str(uuid.uuid4())
        self.path = f'/v1/sessions/{self.session}/turns/{self.turn}'
        if args.round_trip:
            front, _ = self.gateway('candidate', args.binary, args.revision, pin)
            return self.round_trip(owner, front, args)
        self.request(owner, '/v1/mobile/turn', dict(req='send_message', session_id=self.session, content=PROMPT))
        self.start_ms = self.cloud(owner, 'attach_session')['active_turn_started_at_ms']
        assert self.start_ms > 1_000_000_000_000 and self.verifications == 2
        self.running(owner)
        before = self.result(owner)
        # A nonempty body is a target on versioned gateways. Even {} is invalid.
        _, ack = self.request(owner, '/v1/admin/drain', b'')
        assert ack == {'draining': True}
        self.status(owner, total=1, active=1, draining=True)
        print(f'PASS: draining owner is streaming turn {self.turn} since {self.start_ms}', flush=True)

        front, _ = self.gateway('candidate', args.binary, args.revision, pin)
        self.running(front)
        live = self.result(front)
        assert live['seq'] >= before['seq'] and live['events'] == before['events']
        self.status(front, total=0, active=0, draining=False)
        print('PASS: AttachSession, GetHistory and /result follow the original turn and clock', flush=True)

        message = dict(content=FOLLOW, display_role='user', client_id='ios-9')
        _, queued = self.request(front, self.path + '/interleave', message, expected=(202,))
        assert queued == {'queued': True}
        self.release[0].set()
        assert self.started[1].wait(10), ('queued but never injected', self.errors)
        _, progress = self.request(front, self.path + '/result', expected=(202,))
        injected = [event for event in progress['events'] if event['kind'] == 'interleaved']
        assert injected == [dict(kind='interleaved', content=FOLLOW, display_role='user', client_ids=['ios-9'])]
        assert progress['seq'] > live['seq']
        self.running(front)
        self.release[1].set()
        done = self.result(front, terminal=True)
        assert (done['session_id'], done['turn_id'], done['response']) == (self.session, self.turn, FINAL)
        self.completed(front)
        self.status(owner, total=1, active=0, draining=True)
        self.status(front, total=0, active=0, draining=False)
        assert self.verifications == 2
        print('PASS: ios-9 injected once, terminal result and history agree, one owner turn and no replay')

    def runtime(self, addr, revision):
        _, health = self.request(addr, '/health')
        required = {'runtime.upgrade.v1', 'handoff.mobile.v1'}
        assert health['ok'] and required <= set(health['capabilities']), f'{revision} lacks phone handoff support'
        runtime = health['runtime']
        assert runtime['revision'] == revision and runtime['min_protocol'] <= 2 <= runtime['protocol']
        assert 'handoffs' not in runtime
        return runtime

    def phone(self, addr, body, receipt=None):
        headers = {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + self.account,
                   'X-Jcode-Tenant-Grant': self.grant, 'X-Jcode-Turn-Id': self.turn, 'X-Jcode-Stream-Turn': '1',
                   'X-Jcode-Connection-Protocol': '2', 'X-Jcode-Handoff': 'v1',
                   'X-Jcode-Capabilities': 'turns.v1,turns.recovery.v1,handoff.mobile.v1'}
        route = '/v1/mobile/turn'
        if receipt is not None:
            route = '/v1/mobile/resume'
            headers['X-Jcode-Resume'] = receipt
        conn = self.stack.enter_context(closing(http.client.HTTPConnection(addr, timeout=12)))
        conn.request('POST', route, body, headers)
        return self.stack.enter_context(conn.getresponse())

    @staticmethod
    def frames(stream):
        assert stream.status == 200 and stream.getheader('Content-Type').startswith('text/event-stream')
        for line in stream:
            if line.startswith(b'data:'):
                frame = json.loads(line[5:])
                assert stream.readline() in (b'\r\n', b'\n'), 'truncated event'
                yield frame
                if frame['type'] == 'end':
                    return
        raise AssertionError('no terminal event')

    def round_trip(self, owner, front, args):
        runtimes = {owner: self.runtime(owner, args.previous[1]), front: self.runtime(front, args.revision)}
        assert runtimes[owner]['checkpoint'] == runtimes[front]['checkpoint']
        body = json.dumps(dict(req='send_message', session_id=self.session, content=PROMPT)).encode()
        receipts = []
        for index, addr in enumerate((owner, front, owner)):
            if receipts:
                # Rejected probes must neither start work nor consume the current receipt.
                assert 400 <= self.phone(addr, body + b' ', receipts[-1]).status < 500
                if index == 2:
                    assert self.phone(addr, body, receipts[0]).status == 409
            frames = self.frames(self.phone(addr, body, receipts[-1] if receipts else None))
            assert self.started[index].wait(10), ('missing inference', index, self.errors)
            if index == 0:
                self.start_ms = self.cloud(addr, 'attach_session')['active_turn_started_at_ms']
                assert self.start_ms > 1_000_000_000_000
            self.running(addr)
            current = runtimes[addr]
            assert next(f['runtime'] for f in frames if f.get('runtime')) == dict(current=current, stage='running')
            if index < 2:
                dest = front if index == 0 else owner
                if dest == owner:
                    _, ack = self.request(owner, '/v1/admin/undrain', b'')
                    assert ack == {'draining': False}
                target = dict(runtimes[dest], handoffs=['handoff.mobile.v1'])
                _, ack = self.request(addr, '/v1/admin/drain', target)
                assert ack == dict(draining=True, target=target)
                # Read the actual intermediate notice instead of racing the frame throttle.
                waiting = dict(current=current, target=target, stage='waiting')
                assert any(f.get('runtime') == waiting for f in frames)
                message = dict(content=self.transcript[2 * index + 2]['content'], display_role='user',
                               client_id=f'ios-{index}')
                _, queued = self.request(addr, self.path + '/interleave', message, expected=(202,))
                assert queued == {'queued': True}
            self.release[index].set()
            if index < 2:
                assert any(f.get('runtime') == dict(waiting, stage='moving') for f in frames)
            end = next(f for f in frames if f['type'] == 'end')
            assert end['status'] == '200 OK' and len(self.calls) == index + 1
            result = json.loads(end['body'])
            if index < 2:
                assert set(result) == {'mobile_handoff'}
                receipt = result['mobile_handoff']
                assert receipt not in receipts and str(uuid.UUID(receipt)) == receipt
                receipts.append(receipt)
            else:
                assert result['response'] == FINAL and result['session_id'] == self.session
        assert self.phone(owner, body, receipts[-1]).status == 409
        self.completed(owner)
        print('PASS: two fresh handoffs, original clock, stale and altered resumes rejected, one transcript')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('binary', help='candidate gateway')
    parser.add_argument('revision', help='clean short Git hash of the candidate')
    parser.add_argument('--previous', nargs=2, required=True, metavar=('OLDER_GATEWAY', 'REVISION'))
    parser.add_argument('--round-trip', action='store_true', help='migrate and roll back a live negotiated phone turn')
    options = parser.parse_args()
    if not __debug__ or not all(re.fullmatch('[0-9a-f]{7,40}', rev) for rev in [options.revision, options.previous[1]]):
        parser.error('requires assertions enabled and two lowercase Git hashes')
    if options.round_trip and options.revision == options.previous[1]:
        parser.error('--round-trip requires two distinct runtime revisions')
    os.umask(0o077)
    with ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory(dir=os.getenv('JCODE_SCRATCH_DIR'), prefix='mo-')))
        test = Canary(stack, root.resolve(), options.round_trip)
        try:
            test.run(options)
        finally:
            for event in test.release:
                event.set()
