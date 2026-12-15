#!/usr/bin/env python3
"""Preflight a Jcode release or follow a pinned commit through verified publication."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

import check_release_ci as ci

ROOT = Path(__file__).resolve().parents[1]
REPO = '1jehuang/jcode'
CHECKS = [
    ['cargo', 'fmt', '--all', '--', '--check'],
    ['cargo', 'metadata', '--locked', '--format-version', '1'],
    *[[sys.executable, f'scripts/check_{check}.py'] for check in (
        'module_files', 'code_size_budget', 'test_size_budget', 'panic_budget',
        'unsafe_budget', 'swallowed_error_budget', 'wildcard_reexport_budget',
        'dependency_boundaries')],
    [sys.executable, '-m', 'unittest', 'scripts/test_post_discord_release.py'],
]


def preflight():
    """Collect all cheap failures together, without building release binaries."""
    def check(cmd):
        try:
            result = subprocess.run(cmd, cwd=ROOT, text=True, capture_output=True, timeout=300)
        except (OSError, subprocess.TimeoutExpired) as exc:
            return str(exc)
        if result.returncode:
            return result.stdout + result.stderr
        return None

    failed = []
    with ThreadPoolExecutor(max_workers=4) as pool:
        for cmd, error in zip(CHECKS, pool.map(check, CHECKS)):
            if error is not None:
                failed.append(' '.join(cmd))
                print(f'FAILED: {failed[-1]}\n{error}', file=sys.stderr)
    if failed:
        raise ci.Rejected('Fix before pushing: ' + ', '.join(failed))
    print('Preflight passed. Exact-SHA push CI is still required.')


def progress(message):
    print('JCODE_PROGRESS ' + json.dumps({'message': message}), flush=True)


def release_run(tag, sha, api=ci.gh_api, sleep=time.sleep):
    """Allow time for Actions to index a tag. Never attach to another run."""
    endpoint = f'repos/{REPO}/actions/workflows/release.yml/runs?head_sha={sha}&event=push&per_page=100'
    for attempt in range(31):
        runs = ci.objects(api, endpoint, 'workflow_runs')
        matches = [r for r in runs if r.get('head_sha') == sha and r.get('head_branch') == tag
                   and r.get('path') == '.github/workflows/release.yml' and r.get('event') == 'push']
        if matches:
            if len(matches) != 1 or type(matches[0].get('id')) is not int or matches[0]['id'] < 1:
                raise ci.Rejected('Ambiguous or malformed tag workflow evidence')
            return str(matches[0]['id'])
        if attempt < 30:
            progress(f'{tag}: waiting for release.yml on {sha[:9]}')
            sleep(10)
    raise ci.WaitExpired(f'No release.yml push run for {tag} at {sha}. Check the tag trigger, do not retag.')


def verify_publication(run_id, tag, sha):
    # The release workflow can succeed with skipped jobs. Require real installer
    # evidence and independently download *all* assets, including late FreeBSD.
    jobs = ci.objects(ci.gh_api, f'repos/{REPO}/actions/runs/{run_id}/jobs?filter=latest&per_page=100', 'jobs')
    finalize = [job for job in jobs if job.get('name') == 'Finalize release']
    if (len(finalize) != 1 or finalize[0].get('conclusion') != 'success'
            or finalize[0].get('head_sha') != sha or str(finalize[0].get('run_id')) != run_id):
        raise ci.Rejected('Missing successful release finalization')
    for name in ('Publish completed release', 'Verify public assets and exact source provenance',
                 'Smoke test public Linux installer in an isolated home'):
        statuses = [step.get('conclusion') for step in finalize[0].get('steps', [])
                    if step.get('name') == name]
        if statuses != ['success']:
            raise ci.Rejected(f'Missing successful release step: {name}')
    subprocess.run([sys.executable, 'scripts/verify_public_release.py', tag, '--repo', REPO,
                    '--sha', sha], cwd=ROOT, check=True)


def publish(tag, sha):
    if not re.fullmatch(r'v[0-9]+\.[0-9]+\.[0-9]+', tag) or not re.fullmatch(r'[a-f0-9]{40}', sha):
        raise ValueError('Expected vMAJOR.MINOR.PATCH and the full pinned release commit SHA')

    def output(*cmd):
        return subprocess.check_output(cmd, cwd=ROOT, text=True).strip()

    def check_checkout():
        origin = output('git', 'remote', 'get-url', 'origin')
        if output('gh', 'repo', 'view', origin, '--json', 'nameWithOwner', '--jq', '.nameWithOwner') != REPO:
            raise ci.Rejected('Remote publication is restricted to the canonical Jcode repository')
        if output('git', 'rev-parse', 'HEAD') != sha or output('git', 'status', '--porcelain'):
            raise ci.Rejected('Resume in a clean release worktree at the pinned SHA')

    check_checkout()
    progress(f'{tag}: waiting for exact-SHA CI on {sha}')
    ci.authorize(REPO, sha, timeout=10800, emit=progress)
    check_checkout()
    # The helper independently rechecks the gate, version, local and remote
    # tags and source ancestry. It is idempotent after a monitor disconnect.
    subprocess.run(['bash', 'scripts/quick-release.sh', '--remote', '--source-commit', sha, tag],
                   cwd=ROOT, check=True)
    run_id = release_run(tag, sha)
    progress(f'{tag}: https://github.com/{REPO}/actions/runs/{run_id}')
    subprocess.run(['bash', 'scripts/watch_release_run.sh', run_id], cwd=ROOT, check=True,
                   env={**os.environ, 'GH_REPO': REPO})
    verify_publication(run_id, tag, sha)
    print(f'VERIFIED: {tag} at {sha}, release run {run_id}, public downloads and installer smoke passed')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    subs = parser.add_subparsers(dest='action', required=True)
    subs.add_parser('preflight', help='Check the current tree without publishing or building')
    release = subs.add_parser('publish', help='Wait for CI, tag and verify publication, or resume the same release')
    release.add_argument('tag')
    release.add_argument('--sha', required=True)
    args = parser.parse_args()
    try:
        if args.action == 'preflight':
            preflight()
        else:
            publish(args.tag, args.sha)
    except (ci.Rejected, ci.WaitExpired, ValueError, OSError, subprocess.SubprocessError) as exc:
        sys.exit(f'Release not verified: {exc}')


if __name__ == '__main__':
    main()
