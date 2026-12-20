#!/usr/bin/env python3
"""Loopback-only lifecycle probe. No account, provider, VM or remote endpoint."""
import contextlib
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import selectors
import signal
import socket
import subprocess
import tempfile
import time


BINARY = Path(__file__).resolve().parents[1] / 'target/debug/jcode'
HOST = '127.0.0.1'
SESSION = 'lifecycle'


def elapsed(start):
    return round((time.monotonic() - start) * 1000, 2)


@contextlib.contextmanager
def service(args, env, cwd, **pipes):
    proc = subprocess.Popen([BINARY, 'server', *args], cwd=cwd, env=env,
                            stdin=subprocess.DEVNULL, **pipes)
    try:
        yield proc
    finally:
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=5)
        if proc.stderr:
            proc.stderr.close()


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def headers(stream):
    lines = []
    for _ in range(64):
        line = stream.readline(8192)
        require(line.endswith(b'\r\n'), 'truncated upgrade header')
        lines.append(line)
        if line == b'\r\n':
            return b''.join(lines)
    raise RuntimeError('oversized upgrade')


def status(port, admin):
    client = http.client.HTTPConnection(HOST, port, timeout=5)
    try:
        client.request('GET', '/v1/admin/status', headers={'X-Jcode-Admin-Token': admin})
        response = client.getresponse()
        require(response.status == 200, 'local gateway status failed')
        return json.load(response)
    finally:
        client.close()


def generation(port, env, workspace, grant, admin, nonce, n):
    # Forward the real worker upgrade to the real gateway. Instead of a model
    # turn, put one deterministic Call on the upgraded worker-facing leg.
    with socket.create_server((HOST, 0)) as relay:
        relay.settimeout(8)
        args = ['exec-worker', '--connect', f'{HOST}:{relay.getsockname()[1]}',
                '--session', SESSION, '--workdir', str(workspace)]
        start = time.monotonic()
        with service(args, dict(env, JCODE_TENANT_GRANT=grant), workspace.parent) as worker:
            conn, _ = relay.accept()
            with conn, socket.create_connection((HOST, port), timeout=5) as upstream:
                conn.settimeout(8)
                with conn.makefile('rb') as downstream, upstream.makefile('rb') as gateway:
                    upstream.sendall(headers(downstream))
                    reply = headers(gateway)
                    require(reply.startswith(b'HTTP/1.1 101 '), 'gateway rejected worker')
                    conn.sendall(reply)
                    snap = status(port, admin)
                    require(snap['total_worker_connections'] == n and any(
                        w['session_id'] == SESSION and w['workdir'] == str(workspace)
                        for w in snap['active_workers']), 'missing gateway registration')
                    attach = elapsed(start)
                    start = time.monotonic()
                    args = {'file_path': 'marker'}
                    if n == 1:
                        args['content'] = nonce
                    frame = dict(type='call', id=n, name='write' if n == 1 else 'read',
                                 input=args, session_id=SESSION, message_id='canary',
                                 tool_call_id=f'tool-{n}', working_dir=None)
                    conn.sendall(json.dumps(frame).encode() + b'\n')
                    result = json.loads(downstream.readline(65536))
                    require(result['type'] == 'result' and result['id'] == n and
                            not result.get('error'), 'workspace tool failed')
                    require((workspace / 'marker').read_text() == nonce and
                            not (workspace.parent / 'marker').exists(), 'wrong workspace')
                    if n == 2:
                        require(nonce in result['output'], 'reconnected read lost marker')
                    tool = elapsed(start)
                    start = time.monotonic()
                    conn.shutdown(socket.SHUT_WR)
                    require(downstream.read(1) == b'', 'worker did not detach')
                    require(worker.wait(timeout=5) == 0, 'worker did not exit cleanly')
            return dict(generation=n, attach_ms=attach, tool_ms=tool, detach_ms=elapsed(start))


def main():
    with tempfile.TemporaryDirectory(prefix='jcode-lifecycle-') as tmp:
        root = Path(tmp)
        env = {'PATH': os.defpath, 'JCODE_SOCKET': str(root / 'socket'), 'JCODE_TEST_SESSION': '1'}
        for key in ('HOME', 'JCODE_HOME', 'TMPDIR'):
            path = root / key.lower()
            path.mkdir(mode=0o700)
            env[key] = str(path)
        workspace = root / 'workspace'
        workspace.mkdir()
        key, admin, nonce = (secrets.token_hex(24) for _ in range(3))
        payload = f'canary:gateway:{int(time.time()) + 60}'
        grant = payload + '.' + hashlib.sha256(f'{key}:{payload}'.encode()).hexdigest()
        args = ['serverless-gateway', '--bind', f'{HOST}:0', '--storage-root', str(root / 'store'),
                '--auth-proxy', f'http://{HOST}:0']
        start = time.monotonic()
        with service(args, dict(env, JCODE_PROXY_SIGNING_KEY=key, JCODE_ADMIN_TOKEN=admin),
                     root, stderr=subprocess.PIPE, bufsize=0) as gateway:
            with selectors.DefaultSelector() as selector:
                selector.register(gateway.stderr, selectors.EVENT_READ)
                deadline = start + 10
                while selector.select(max(0, deadline - time.monotonic())):
                    line = gateway.stderr.readline(8192)
                    if not line:
                        raise RuntimeError('gateway exited before ready')
                    match = re.search(rb'listening on 127\.0\.0\.1:(\d+)\s*$', line)
                    if match:
                        break
                else:
                    raise TimeoutError('gateway startup')
            port = int(match[1])
            require(status(port, admin)['total_worker_connections'] == 0, 'not a new service')
            startup = elapsed(start)
            samples = [generation(port, env, workspace, grant, admin, nonce, n) for n in (1, 2)]
            start = time.monotonic()
            gateway.send_signal(signal.SIGINT)
            require(gateway.wait(timeout=5) == 0, 'gateway stop failed')
            with socket.socket() as sock:
                require(sock.connect_ex((HOST, port)) != 0, 'listener survived stop')
            print(json.dumps(dict(gateway_start_ms=startup, samples=samples, gateway_stop_ms=elapsed(start),
                                  scope='host-only, real upgrade and tools, synthetic call dispatch')))


if __name__ == '__main__':
    main()
