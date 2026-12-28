"""Opt-in acceptance: build the elastic sandbox image first. Uses only disposable volumes."""
import asyncio
import hashlib
import json
import os
from pathlib import Path
import secrets
import ssl
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


async def main():
    with tempfile.TemporaryDirectory(dir=os.getenv('JCODE_SCRATCH_DIR')) as scratch:
        cert, key = [str(Path(scratch) / name) for name in ('cert.pem', 'key.pem')]
        subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
                        '-keyout', key, '-out', cert, '-subj', '/CN=localhost',
                        '-addext', 'subjectAltName=IP:127.0.0.1'], check=True, stderr=subprocess.DEVNULL)
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain(cert, key)
        connections = asyncio.Queue()
        session = 'accept-' + secrets.token_hex(12)

        async def accept(r, w):
            headers = await r.readuntil(b'\r\n\r\n')
            assert headers.startswith(f'POST /v1/sessions/{session}/worker HTTP/1.1'.encode())
            assert b'X-Jcode-Env: elastic-linux\r\n' in headers
            w.write(b'HTTP/1.1 101 Switching Protocols\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n')
            await w.drain()
            await connections.put((r, w))

        async with await asyncio.start_server(accept, '127.0.0.1', 0, ssl=tls) as server:
            port = server.sockets[0].getsockname()[1]
            for tenant in ('alpha', 'beta'):
                digest = hashlib.sha256(json.dumps(['127.0.0.1', port, tenant, session]).encode()).hexdigest()
                name = 'jcode-elastic-' + digest
                def active():
                    return subprocess.run(['docker', 'container', 'inspect', name],
                                          capture_output=True).returncode == 0
                p = await asyncio.create_subprocess_exec(sys.executable, ROOT / 'scripts/elastic_sandbox_relay.py',
                    '--session', session, '--gateway', f'https://127.0.0.1:{port}', '--idle-seconds', '1',
                    env={**os.environ, 'SSL_CERT_FILE': cert, 'JCODE_TENANT_GRANT': tenant + ':fixture:123.test'})
                try:
                    r, w = await asyncio.wait_for(connections.get(), 8)
                    async def hook(id_, cmd):
                        frame = dict(type='run_hook', id=id_, command=cmd, stdin_json='', timeout_ms=10000)
                        w.write(json.dumps(frame).encode() + b'\n')
                        await w.drain()
                        result = json.loads(await asyncio.wait_for(r.readline(), 15))
                        assert result['type'] == 'hook_result' and result['id'] == id_, result
                        return result['outcome']
                    assert not active(), 'compute should not start at attach'
                    if tenant == 'alpha':
                        first = await hook(1, 'test "$(id -u)" = 65532 && test -z "$JCODE_TENANT_GRANT" && '
                                           'test ! -e /var/run/docker.sock && sleep 2 && printf dirty > untracked && '
                                           'touch /tmp/transient && echo ok')
                        assert first['exit_code'] == 0 and first['stdout'].strip() == 'ok', first
                        for _ in range(40):
                            await asyncio.sleep(.15)
                            if not active():
                                break
                        assert not active(), 'idle container was not removed'
                        woke = await hook(2, 'test ! -e /tmp/transient && cat untracked')
                        assert woke['stdout'] == 'dirty' and woke['exit_code'] == 0, woke
                        call = dict(type='call', id=4, name='read', input={'file_path': '/workspace/untracked'},
                                    session_id=session, message_id='m', tool_call_id='t')
                        w.write(json.dumps(call).encode() + b'\n')
                        await w.drain()
                        reply = json.loads(await asyncio.wait_for(r.readline(), 10))
                        assert reply['type'] == 'result' and not reply.get('error') and 'dirty' in reply['output'], reply
                    else:
                        other = await hook(3, 'test ! -e untracked && pwd')
                        assert other['stdout'].strip() == '/workspace' and other['exit_code'] == 0, other
                    w.close()
                    await w.wait_closed()
                    assert await asyncio.wait_for(p.wait(), 15) == 0
                    assert not active()
                finally:
                    if p.returncode is None:
                        p.terminate()
                        await p.wait()
                    # Only names derived from this test's random session are removed.
                    subprocess.run(['docker', 'rm', '-f', name], capture_output=True)
                    subprocess.run(['docker', 'volume', 'rm', 'jcode-elastic-work-' + digest], capture_output=True)
    print('PASS: lazy start, active call survives idle limit, idle removal, dirty workspace recovery, tenant separation, disconnect cleanup')


if __name__ == '__main__':
    asyncio.run(main())
