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
    print('Preflight passed. Exact-SHA main-branch CI is still required.')


def progress(message):
    print('JCODE_PROGRESS ' + json.dumps({'message': message}), flush=True)


def request_ci(sha):
    """Request one missing run, never rerun failed CI or treat dispatch as approval."""
    ci.validate_inputs(REPO, sha, 0, 0)
    sha = sha.lower()
    existing = (ci.latest_source_run(REPO, sha, ci.gh_api)
                or ci.latest_source_run(REPO, sha, ci.gh_api, recent=True))
    if existing is not None:
        progress(f'CI run {existing["id"]} already exists for {sha}, not dispatching again')
        return

    # Dispatch by trusted branch, not by an arbitrary checkout input. GitHub
    # resolves the ref at dispatch time. Fail closed if it moves underneath us.
    ref = f'repos/{REPO}/git/ref/heads/master'
    if ci.gh_api(ref)['object']['sha'] != sha:
        raise ci.Rejected(f'No CI for {sha} and it is not the current master head')
    subprocess.run(['gh', 'workflow', 'run', 'ci.yml', '--repo', REPO, '--ref', 'master'],
                   check=True, timeout=60, stdin=subprocess.DEVNULL)
    if ci.gh_api(ref)['object']['sha'] != sha:
        raise ci.Rejected(f'master changed during CI dispatch. Verify the run SHA before resuming {sha}')
    progress(f'Requested CI for {sha}')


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
    endpoint = f'repos/{REPO}/actions/runs/{run_id}'

    def successful_attempt():
        run = ci.gh_api(endpoint)
        if (not isinstance(run, dict) or run.get('id') != int(run_id)
                or run.get('event') != 'push' or run.get('head_branch') != tag
                or run.get('head_sha') != sha or run.get('path') != '.github/workflows/release.yml'
                or type(run.get('run_attempt')) is not int or run['run_attempt'] < 1
                or ci.status_reason(run, 'Release workflow')):
            raise ci.Rejected('Expected a successful release.yml push for the pinned tag and SHA')
        return run['run_attempt']

    attempt = successful_attempt()
    jobs = ci.objects(ci.gh_api, f'{endpoint}/attempts/{attempt}/jobs?per_page=100', 'jobs')

    def require(job_name, *steps):
        matches = [j for j in jobs if j.get('name') == job_name]
        if (len(matches) != 1 or matches[0].get('run_id') != int(run_id)
                or matches[0].get('run_attempt', attempt) != attempt
                or matches[0].get('head_sha') != sha or ci.status_reason(matches[0], job_name)):
            raise ci.Rejected(f'Missing successful job in release attempt {attempt}: {job_name}')
        evidence = matches[0].get('steps')
        if not isinstance(evidence, list) or not all(isinstance(s, dict) for s in evidence):
            raise ci.Rejected(f'Malformed step evidence: {job_name}')
        for name in steps:
            if [s.get('conclusion') for s in evidence if s.get('name') == name] != ['success']:
                raise ci.Rejected(f'Missing successful release step: {name}')
        return evidence

    # An overall green workflow can still include skipped or advisory jobs.
    require('Finalize release', 'Verify staged assets before publication', 'Publish completed release',
            'Verify public assets and exact source provenance',
            'Smoke test public Linux installer in an isolated home')
    for arch in ('aarch64', 'x86_64'):
        require(f'Build ({arch}-apple-darwin)', 'Package binary', 'Publish asset to release')
    windows = require('Sign and publish Windows assets', 'Determine signing mode',
                      'Verify signatures and package Windows assets', 'Publish Windows assets to release')
    signed = [s.get('conclusion') for s in windows if s.get('name') == 'Authenticode-sign Windows binaries']
    if signed == ['skipped']:
        notes = ci.gh_api(f'repos/{REPO}/releases/tags/{tag}').get('body')
        if (not isinstance(notes, str) or 'Windows executables are **unsigned**' not in notes
                or 'WINDOWS_SIGNING_REQUIRED=false' not in notes):
            raise ci.Rejected('Windows signing skipped without a disclosed unsigned release override')
        signing = 'Windows UNSIGNED (WINDOWS_SIGNING_REQUIRED=false)'
    elif signed == ['success']:
        signing = 'Windows Authenticode verified by release workflow'
    else:
        raise ci.Rejected('Missing or failed Windows signing evidence')

    # Download *all* assets, including the asynchronous FreeBSD build.
    subprocess.run([sys.executable, 'scripts/verify_public_release.py', tag, '--repo', REPO,
                    '--sha', sha], cwd=ROOT, check=True)
    if successful_attempt() != attempt:
        raise ci.Rejected('Release attempt changed during verification. Resume the same tag and SHA.')
    return signing


def require_open_patch(tag):
    """An automatic patch must never take over a draft or supersede a newer release."""
    major, minor, patch = map(int, tag[1:].split('.'))
    expected = f'v{major}.{minor}.{patch - 1}'
    latest = ci.gh_api(f'repos/{REPO}/releases/latest')
    if patch < 1 or latest['draft'] or latest['prerelease'] or latest['tag_name'] != expected:
        raise ci.Rejected(f'{tag} is not the next patch after the latest public release')
    # A draft need not have a tag ref and can be absent from releases/tags/<tag>.
    pages = ci.gh_api(f'repos/{REPO}/releases?per_page=100', paginated=True)
    if not pages or not all(isinstance(page, list) for page in pages):
        raise ci.Rejected('Incomplete release inventory')
    if any(item['tag_name'] == tag for page in pages for item in page):
        raise ci.Rejected(f'{tag} is already reserved on GitHub')


def publish(tag, sha, *, auto_patch=False):
    if not re.fullmatch(r'v[0-9]+\.[0-9]+\.[0-9]+', tag) or not re.fullmatch(r'[a-f0-9]{40}', sha):
        raise ValueError('Expected vMAJOR.MINOR.PATCH and the full pinned release commit SHA')

    def output(*cmd):
        return subprocess.check_output(cmd, cwd=ROOT, text=True).strip()

    def check_checkout():
        origin = output('git', 'remote', 'get-url', 'origin')
        if output('git', 'remote', 'get-url', '--push', '--all', 'origin').splitlines() != [origin]:
            raise ci.Rejected('Release requires a single origin push URL matching its fetch URL')
        if output('gh', 'repo', 'view', origin, '--json', 'nameWithOwner', '--jq', '.nameWithOwner') != REPO:
            raise ci.Rejected('Remote publication is restricted to the canonical Jcode repository')
        if output('git', 'rev-parse', 'HEAD') != sha or output('git', 'status', '--porcelain'):
            raise ci.Rejected('Resume in a clean release worktree at the pinned SHA')

    def check_tag(*, allow_new=False):
        ref = f'refs/tags/{tag}'
        lines = output('git', 'ls-remote', '--tags', 'origin', ref, ref + '^{}').splitlines()
        if not lines and allow_new:
            history = ci.objects(ci.gh_api, f'repos/{REPO}/actions/workflows/release.yml/runs'
                                 f'?branch={tag}&event=push&per_page=100', 'workflow_runs')
            if history:
                raise ci.Rejected('Missing remote tag with existing release history. Do not retag.')
            if auto_patch:
                # Runs after exact-SHA CI. The earlier allocation can be hours old.
                require_open_patch(tag)
                # Master may have moved to a new version since allocation.
                subprocess.run(['git', 'fetch', '--quiet', 'origin', 'master'], cwd=ROOT, check=True, timeout=1200)
                subprocess.run(['git', 'merge-base', '--is-ancestor', sha, 'FETCH_HEAD'], cwd=ROOT, check=True, timeout=60)
                live = re.search(r'(?m)^version = "([^"]+)"', output('git', 'show', 'FETCH_HEAD:Cargo.toml'))
                if not live or f'v{live[1]}' != tag:
                    raise ci.Rejected(f'Public master no longer prepares {tag}')
                for line in output('git', 'ls-remote', '--tags', '--refs', 'origin', 'v*').splitlines():
                    other = line.split('refs/tags/', 1)[1]
                    if (re.fullmatch(r'v\d+\.\d+\.\d+', other)
                            and tuple(map(int, other[1:].split('.'))) >= tuple(map(int, tag[1:].split('.')))):
                        raise ci.Rejected(f'Another release already owns {other}')
            return
        refs = {name: oid for oid, name in (line.split('\t') for line in lines)}
        if ref not in refs or refs.get(ref + '^{}', refs[ref]) != sha:
            raise ci.Rejected(f'Remote tag {tag} is missing or no longer points to {sha}')

    check_checkout()
    request_ci(sha)
    progress(f'{tag}: waiting for exact-SHA CI on {sha}')
    # A burst of pushes can leave native macOS queued for hours. This is
    # only the outer wait. Failed jobs still stop it on the next poll.
    # Maintainer policy: CI is advisory for stable releases, so red or slow
    # CI never blocks a patch. Builds and public verification still gate.
    try:
        ci.authorize(REPO, sha, timeout=0, emit=progress, quality=True)
    except (ci.Rejected, ci.WaitExpired) as exc:
        progress(f'WARNING (CI advisory, not blocking): {exc}')
    check_checkout()
    check_tag(allow_new=True)
    # The helper independently rechecks the gate, version, local and remote
    # tags and source ancestry. It is idempotent after a monitor disconnect.
    subprocess.run(['bash', 'scripts/quick-release.sh', '--remote', '--source-commit', sha, tag],
                   cwd=ROOT, check=True)
    check_tag()
    run_id = release_run(tag, sha)
    progress(f'{tag}: https://github.com/{REPO}/actions/runs/{run_id}')
    subprocess.run(['bash', 'scripts/watch_release_run.sh', run_id], cwd=ROOT, check=True,
                   env={**os.environ, 'GH_REPO': REPO})
    signing = verify_publication(run_id, tag, sha)
    check_tag()
    print(f'VERIFIED: {tag} at {sha}, release run {run_id}, public downloads and installer smoke passed. {signing}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    subs = parser.add_subparsers(dest='action', required=True)
    subs.add_parser('preflight', help='Check the current tree without publishing or building')
    request = subs.add_parser('request-ci', help='Request missing CI for the master head without tagging')
    request.add_argument('--sha', required=True)
    release = subs.add_parser('publish', help='Wait for CI, tag and verify publication, or resume the same release')
    release.add_argument('tag')
    release.add_argument('--sha', required=True)
    release.add_argument('--auto-patch', action='store_true', help='Recheck patch and draft reservations before tagging')
    args = parser.parse_args()
    try:
        if args.action == 'preflight':
            preflight()
        elif args.action == 'request-ci':
            request_ci(args.sha)
        else:
            publish(args.tag, args.sha, auto_patch=args.auto_patch)
    except (ci.Rejected, ci.WaitExpired, ValueError, KeyError, OSError, subprocess.SubprocessError) as exc:
        sys.exit(f'Release not verified: {exc}')


if __name__ == '__main__':
    main()
