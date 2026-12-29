#!/usr/bin/env python3
"""Exercise a Linux glibc gateway after a transcript burst. No live services.

Run with --binary /path/to/jcode. Allow one minute for the maintenance tick.
Use --disabled as an optional negative control on the same binary.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import select
import signal
import subprocess
import tempfile
import time


def exercise(binary, root, disabled):
    sessions = root / 'store/tenants/fixture/sessions'
    sessions.mkdir(parents=True)
    text = 'synthetic viewer transcript ' * 18
    turns = [dict(prompt=str(i), response=text, tools=[dict(name='test', intent=text)])
             for i in range(6000)]
    (sessions / 'viewer.json').write_text(json.dumps(dict(turns=turns)))
    token = secrets.token_hex(24)
    env = dict(HOME=str(root), JCODE_HOME=str(root / '.jcode'), TMPDIR=str(root),
               JCODE_TEST_SESSION='1', JCODE_NO_TELEMETRY='1', PATH=os.defpath,
               JCODE_SOCKET=str(root / 'socket'), JCODE_PROXY_SIGNING_KEY=secrets.token_hex(32),
               JCODE_ADMIN_TOKEN=token, JCODE_API_BASE='http://127.0.0.1:1/v1',
               JCODE_HEAP_RETENTION_TRIM_MB='0' if disabled else '8', TOKIO_WORKER_THREADS='4')
    command = [binary, '--no-update', '--no-selfdev', 'server', 'serverless-gateway',
               '--bind', '127.0.0.1:0', '--storage-root', root / 'store',
               '--auth-proxy', 'http://127.0.0.1:1']
    with subprocess.Popen(command, env=env, cwd=root, stderr=subprocess.PIPE) as proc:
        try:
            deadline = time.monotonic() + 30
            output = b''
            while not (match := re.search(rb'listening on 127\.0\.0\.1:(\d+)\n', output)):
                if not select.select([proc.stderr], [], [], max(0, deadline - time.monotonic()))[0]:
                    raise TimeoutError('gateway did not start')
                chunk = os.read(proc.stderr.fileno(), 4096)
                if not chunk:
                    raise RuntimeError('gateway exited before binding')
                output += chunk

            def request(path, method='GET'):
                conn = http.client.HTTPConnection('127.0.0.1', int(match[1]), timeout=20)
                try:
                    conn.request(method, '/v1/admin/' + path, headers={'X-Jcode-Admin-Token': token})
                    response = conn.getresponse()
                    if response.status != 200:
                        raise RuntimeError(f'{method} {path}: {response.status}')
                    return response.read()
                finally:
                    conn.close()

            def read_view(_):
                body = request('session/fixture/viewer')
                if body.count(b'"prompt"') != len(turns):
                    raise RuntimeError('incomplete transcript')
                return hashlib.sha256(body).digest()

            def anonymous_mib():
                status = Path(f'/proc/{proc.pid}/status').read_text()
                return int(re.search(r'RssAnon:\s+(\d+) kB', status)[1]) // 1024

            with ThreadPoolExecutor(max_workers=8) as pool:
                digests = set(pool.map(read_view, range(24)))
            if not json.loads(request('drain', 'POST'))['draining']:
                raise RuntimeError('gateway did not start draining')
            # Let idle blocking-pool threads exit before measuring retention.
            time.sleep(15)
            before = anonymous_mib()
            time.sleep(50)
            after = anonymous_mib()
            print(f'RssAnon: {before} -> {after} MiB (disabled={disabled})')
            if digests != {read_view(0)} or not json.loads(request('status'))['draining']:
                raise RuntimeError('draining gateway lost state')
            if not disabled and (before < 16 or after > before - 8):
                raise RuntimeError('did not observe a retained heap release')
        finally:
            if proc.poll() is None:
                proc.send_signal(signal.SIGINT)
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                raise
        if proc.returncode != 0:
            raise RuntimeError(f'gateway exit {proc.returncode}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', required=True, type=Path)
    parser.add_argument('--disabled', action='store_true')
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(dir=os.getenv('JCODE_SCRATCH_DIR')) as directory:
        exercise(args.binary.resolve(strict=True), Path(directory), args.disabled)
