#!/usr/bin/env python3
"""Exercise an original native session from a mobile Linux test binary.

Supply trusted local test executables (cargo test --lib --no-run), a backend
checkout with its Worker test dependencies, and the local execution guest
image. No cloud services, phone, model login, real account or broker needed.
"""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import select
import shutil
import subprocess
import time
from urllib.parse import urlsplit
import uuid

from test_sandbox import pinned_guest

APP_TEST = 'serverless_runtime::sandbox::tests::continuity::original_chat_across_disconnect'
CORE_TEST = 'execution::continuity::tests::continuity_loopback'


@contextmanager
def relay(args, guest_env):
    directory = (args.backend / 'workers/api').resolve(strict=True)
    test = directory / 'test/mobile-continuity-loopback.mjs'
    bundle = args.bundle.resolve(strict=True) if args.bundle else 'source'
    mode = 'none' if args.expired else 'live-expiry'
    sid = f'session_finch_{time.time_ns() // 1_000_000}_{uuid.uuid4().hex[:16]}'
    env = {k: guest_env[k] for k in ('HOME', 'TMPDIR', 'PATH', 'JCODE_TEST_SESSION', 'JCODE_HOME')}
    env.update(NPM_CONFIG_OFFLINE='true', WRANGLER_SEND_METRICS='false', WRANGLER_LOG='error')
    process = subprocess.Popen([shutil.which('node') or 'node', test, bundle, sid, mode],
                               cwd=directory, text=True, stdin=subprocess.PIPE,
                               stdout=subprocess.PIPE, env=env)
    try:
        if not select.select([process.stdout], [], [], 30)[0]:
            raise RuntimeError('Local Worker startup timed out')
        state = json.loads(process.stdout.readline())
        url = urlsplit(state['base'])
        if (not url.port or state['base'] != f'http://127.0.0.1:{url.port}/v1'
                or state['session_id'] != sid or not state['key']):
            raise RuntimeError('Unexpected relay fixture')
        yield dict(JCODE_CONTINUITY_SESSION_ID=sid, JCODE_CONTINUITY_RELAY_PORT=str(url.port),
                   JCODE_CONTINUITY_TOKEN=state['key'])
    finally:
        process.stdin.close()
        try:
            process.wait(10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
            raise
        finally:
            process.stdout.close()
        if process.returncode:
            raise RuntimeError('Local Worker failed')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--backend', type=Path, required=True)
    parser.add_argument('--image', required=True)
    parser.add_argument('--binary', type=Path, required=True, help='jcode-app-core test binary')
    parser.add_argument('--mobile', type=Path, required=True, help='jcode-mobile-core or GPUI test binary')
    parser.add_argument('--mobile-test', default=CORE_TEST, help='exact mobile test name')
    parser.add_argument('--bundle', type=Path, help='approved Worker candidate directory instead of source')
    parser.add_argument('--expired', action='store_true', help='seed an expired heartbeat instead of waiting 45s')
    args = parser.parse_args()
    os.umask(0o077)
    for binary, test in ((args.binary, APP_TEST), (args.mobile, args.mobile_test)):
        tests = subprocess.check_output([binary.resolve(strict=True), '--list', '--exact', test],
                                        text=True, timeout=15, env={'PATH': os.defpath})
        if f'{test}: test' not in tests.splitlines():
            parser.error(f'could not find {test} in {binary}')
    guest = args.backend / 'infra/jcode-cloud/execution'
    with pinned_guest(guest, args.image) as (env, _, _), relay(args, env) as settings:
        env.update(settings, JCODE_CONTINUITY_CLIENT=str(args.mobile.resolve()),
                   JCODE_CONTINUITY_CLIENT_TEST=args.mobile_test)
        result = subprocess.run([args.binary.resolve(), '--ignored', '--exact', APP_TEST, '--nocapture'],
                                timeout=185, text=True, env=env, stdout=subprocess.PIPE)
        print(result.stdout, flush=True)
        result.check_returncode()
        if 'test result: ok. 1 passed' not in result.stdout:
            raise RuntimeError('The selected binary did not run the continuity test')


if __name__ == '__main__':
    main()
