#!/usr/bin/env python3
"""Probe dirty workspace persistence across two separately launched exec-workers."""
import argparse
import asyncio
import json
import re
import secrets
import shlex
from pathlib import PurePosixPath


async def probe(args):
    # A different kernel boot ID is necessary, not sufficient, evidence of a
    # guest restart. The launcher/operator owns freeze, restore and placement.
    directory = PurePosixPath(args.workspace)
    if not directory.is_absolute() or '..' in directory.parts:
        raise ValueError('workspace must be an absolute guest directory')
    token = args.token or secrets.token_hex(16)
    if not re.fullmatch('[0-9a-f]{32}', token):
        raise ValueError('invalid fixture token')
    if args.phase == 'verify' and not (args.token and args.previous_boot):
        raise ValueError('verify needs --token and --previous-boot from prepare')
    uuid = r'[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}'
    if args.previous_boot and not re.fullmatch(uuid, args.previous_boot):
        raise ValueError('invalid previous boot ID')
    fixture = shlex.quote(str(directory / ('.jcode-restore-probe-' + token)))
    script = 'set -eu\numask 077\n'
    if args.phase == 'prepare':
        script += f'''mkdir {fixture}
cd {fixture}
git init -q
printf 'base\\n' > tracked
git add tracked
git -c user.name=probe -c user.email=probe@invalid -c commit.gpgsign=false commit -qm seed
printf '%s\\000pending\\n' {token} > tracked
printf '%s\\000untracked\\n' {token} > loose
'''
    else:
        script += f'''cd {fixture}
test "$(git show HEAD:tracked)" = base
test "$(git status --porcelain --untracked-files=all)" = ' M tracked
?? loose'
printf '%s\\000pending\\n' {token} | cmp - tracked
printf '%s\\000untracked\\n' {token} | cmp - loose
'''
    script += 'cat /proc/sys/kernel/random/boot_id\n'
    frame = dict(type='run_hook', id=1, command=script, stdin_json='',
                 working_dir=str(directory), timeout_ms=15000)
    proc = await asyncio.create_subprocess_exec(*args.worker, stdin=-1, stdout=-1)
    try:
        proc.stdin.write(json.dumps(frame).encode() + b'\n')
        await proc.stdin.drain()
        line = await asyncio.wait_for(proc.stdout.readline(), 30)
        reply = json.loads(line)
        if reply.get('type') != 'hook_result' or reply.get('id') != 1:
            raise ValueError('unexpected worker response')
        result = reply['outcome']
        if result['exit_code'] or result['timed_out']:
            raise RuntimeError('guest workspace probe failed: ' + result['stderr'][:500])
        boot = result['stdout'].strip()
        if not re.fullmatch(uuid, boot):
            raise ValueError('no valid guest boot ID')
        if boot == args.previous_boot and not args.same_boot_smoke:
            raise ValueError('same boot: restarting a worker is not a restore test')
        print(json.dumps(dict(phase=args.phase, token=token, boot=boot,
                              same_boot_smoke=args.same_boot_smoke)))
    finally:
        proc.stdin.close()
        try:
            await asyncio.wait_for(proc.wait(), 2)
        except asyncio.TimeoutError:
            proc.kill()
            await proc.wait()


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('phase', choices=['prepare', 'verify'])
    p.add_argument('--workspace', required=True)
    p.add_argument('--token')
    p.add_argument('--previous-boot')
    p.add_argument('--same-boot-smoke', action='store_true')
    p.add_argument('worker', nargs='+', help='trusted launcher argv, after --')
    asyncio.run(probe(p.parse_intermixed_args()))
