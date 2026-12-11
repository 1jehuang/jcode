#!/usr/bin/env python3
"""Single-operator canary: bridge a named gateway worker to disposable Linux compute."""
import argparse
import asyncio
import hashlib
import json
import os
from pathlib import Path
import re
import ssl
from urllib.parse import urlsplit

MAX_FRAME = 32 * 1024 * 1024
LAUNCHER = Path(__file__).with_name('elastic-sandbox-worker')


async def relay(reader, writer, key, idle):
    """Keep the lightweight attachment, not the container, between bursts."""
    incoming = asyncio.create_task(reader.readline())
    outgoing = proc = None
    pending = set()

    async def suspend():
        nonlocal proc, outgoing
        if outgoing:
            outgoing.cancel()
            await asyncio.gather(outgoing, return_exceptions=True)
            outgoing = None
        if proc:
            proc.stdin.close()  # worker aborts outstanding tasks on EOF
            await asyncio.wait_for(proc.wait(), 15)
            proc = None

    try:
        while True:
            tasks = [incoming] if outgoing is None else [incoming, outgoing]
            done, _ = await asyncio.wait(tasks, timeout=idle if proc and not pending else None,
                                         return_when=asyncio.FIRST_COMPLETED)
            if not done:
                await suspend()
                continue
            if outgoing in done:
                line = outgoing.result()
                if not line:
                    raise RuntimeError('Linux worker disconnected; no calls were replayed')
                frame = json.loads(line)
                if frame['type'] in ('result', 'env_info', 'hook_result'):
                    pending.discard(frame['id'])
                writer.write(line)
                await writer.drain()
                outgoing = asyncio.create_task(proc.stdout.readline())
            if incoming in done:
                line = incoming.result()
                if not line:
                    break
                frame = json.loads(line)
                if frame['type'] not in ('call', 'probe_env', 'run_hook', 'cancel'):
                    raise ValueError('unknown gateway frame')
                incoming = asyncio.create_task(reader.readline())
                if frame['type'] == 'cancel' and frame['id'] not in pending:
                    continue
                if proc is None:
                    proc = await asyncio.create_subprocess_exec(
                        LAUNCHER, key, stdin=asyncio.subprocess.PIPE,
                        stdout=asyncio.subprocess.PIPE, limit=MAX_FRAME)
                    outgoing = asyncio.create_task(proc.stdout.readline())
                if frame['type'] == 'cancel':
                    pending.discard(frame['id'])  # aborted calls do not send a result
                else:
                    frame['working_dir'] = '/workspace'
                    line = json.dumps(frame, separators=(',', ':')).encode() + b'\n'
                    pending.add(frame['id'])
                proc.stdin.write(line)
                await proc.stdin.drain()
    finally:
        incoming.cancel()
        await asyncio.gather(incoming, return_exceptions=True)
        await suspend()


async def attach(args):
    url = urlsplit(args.gateway)
    if (url.scheme != 'https' or not url.hostname or url.username or url.password
            or url.path not in ('', '/') or url.query or url.fragment):
        raise ValueError('expected a trusted HTTPS gateway origin')
    if not re.fullmatch(r'[A-Za-z0-9_.-]{1,128}', args.session):
        raise ValueError('invalid session ID')
    grant = os.environ.pop('JCODE_TENANT_GRANT', '')
    if not grant or not re.fullmatch(r'[!-~]+', grant):
        raise ValueError('set JCODE_TENANT_GRANT on the relay host')
    if not 1 <= args.idle_seconds <= 3600:
        raise ValueError('idle timeout must be 1..3600 seconds')
    r, w = await asyncio.wait_for(asyncio.open_connection(
        url.hostname, url.port or 443, ssl=ssl.create_default_context(), limit=MAX_FRAME), 15)
    try:
        w.write((f'POST /v1/sessions/{args.session}/worker HTTP/1.1\r\nHost: {url.netloc}\r\n'
                 f'X-Jcode-Tenant-Grant: {grant}\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n'
                 'X-Jcode-Env: elastic-linux\r\nX-Jcode-Workdir: /workspace\r\n'
                 'X-Jcode-Capabilities: exec_worker.v1,output_chunk.v1,probe_env.v1,run_hook.v1\r\n\r\n').encode('ascii'))
        await w.drain()
        headers = await asyncio.wait_for(r.readuntil(b'\r\n\r\n'), 15)
        if headers.split(b'\r\n', 1)[0].split()[:2] != [b'HTTP/1.1', b'101']:
            raise RuntimeError('gateway rejected worker attachment')
        # Only read the signer’s tenant field AFTER this TLS origin accepted the grant.
        # Include the authority so a staging identity never opens a production volume.
        tenant, sep, _ = grant.partition(':')
        if not sep or not tenant:
            raise ValueError('unsupported grant identity format')
        identity = [url.hostname.lower(), url.port or 443, tenant, args.session]
        key = hashlib.sha256(json.dumps(identity).encode()).hexdigest()
        await relay(r, w, key, args.idle_seconds)
    finally:
        w.close()
        await w.wait_closed()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--session', required=True)
    parser.add_argument('--gateway', default='https://runtime.jcode.sh')
    parser.add_argument('--idle-seconds', type=int, default=60)
    asyncio.run(attach(parser.parse_args()))
