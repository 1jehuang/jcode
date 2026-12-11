#!/usr/bin/env python3
"""Run an eligible publisher off the reload path and watch its exact public commit."""
import datetime
import fcntl
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

REPO = '1jehuang/jcode'
API = f'repos/{REPO}'


def gh(*args):
    return subprocess.check_output(['gh', *args], text=True, timeout=45).strip()


SNAPSHOT_ARCHIVES = ('jcode-linux-x86_64.tar.gz', 'jcode-macos-aarch64.tar.gz')


def snapshot_command(command):
    return list(command[:4]) == ['gh', 'workflow', 'run', 'selfdev-snapshot.yml']


def probe(sha, run_id, *, snapshot=False):
    if run_id:
        run = json.loads(gh('run', 'view', run_id, '--repo', REPO, '--json', 'status,conclusion'))
        if run['status'] == 'completed' and run['conclusion'] != 'success':
            return 'failed', f'Actions run {run_id}: {run["conclusion"]}'
        if snapshot and run['status'] != 'completed':
            return 'waiting', f'Linux and macOS snapshot run {run_id}: {run["status"]}'
    if snapshot:
        tag = f'selfdev-{sha}'
        release = json.loads(gh('api', f'{API}/releases/tags/{tag}'))
        if release['tag_name'] != tag or release['draft'] or not release['prerelease']:
            return 'waiting', f'{tag} is not a public prerelease'
        assets = {a['name']: a for a in release['assets'] if a['state'] == 'uploaded' and a['size'] > 0}
        missing = {*SNAPSHOT_ARCHIVES, 'SHA256SUMS'} - assets.keys()
        if missing:
            return 'waiting', f'{tag} missing uploaded assets: {", ".join(sorted(missing))}'
        if gh('api', f'{API}/commits/{tag}', '--jq', '.sha') != sha:
            return 'waiting', f'{tag} does not resolve to {sha}'
        sums_id = assets['SHA256SUMS']['id']
        sums = gh('api', f'{API}/releases/assets/{sums_id}', '-H', 'Accept: application/octet-stream')
        covered = {}
        for digest, name in re.findall(r'^([0-9a-fA-F]{64}) [ *](?:\./)?([^\r\n]+)\r?$', sums, re.MULTILINE):
            if name in SNAPSHOT_ARCHIVES:
                if name in covered:
                    return 'waiting', f'{tag}: duplicate checksum for {name}'
                covered[name] = f'sha256:{digest.lower()}'
        for name in SNAPSHOT_ARCHIVES:
            digest = assets[name].get('digest')
            if name not in covered or (digest and digest != covered[name]):
                return 'waiting', f'{tag}: missing or mismatched checksum for {name}'
        return 'published', f'{tag}: public tag, Linux and macOS downloads, and checksum entries confirmed'

    releases = json.loads(gh('api', f'{API}/releases?per_page=100'))
    for release in releases:
        tag = release['tag_name']
        if release['target_commitish'] != sha or not re.fullmatch(r'v\d+\.\d+\.\d+', tag):
            continue
        if release['draft']:
            return 'waiting', f'{tag} is still a draft'
        assets = {a['name'] for a in release['assets'] if a['state'] == 'uploaded' and a['size'] > 0}
        if {'jcode-linux-x86_64.tar.gz', 'SHA256SUMS'} <= assets and gh('api', f'{API}/commits/{tag}', '--jq', '.sha') == sha:
            return 'published', f'{tag}: public tag and Linux download confirmed'
    return 'waiting', 'No matching public Linux release yet'


def main(sha, command):
    if not re.fullmatch('[0-9a-f]{40}', sha):
        raise ValueError('expected full commit SHA')
    root = Path(os.environ.get('JCODE_HOME', Path.home() / '.jcode')) / 'logs/release-watch'
    root.mkdir(parents=True, exist_ok=True)
    with (root / (sha + '.lock')).open('a') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return
        record = root / (sha + '.json')
        link = root / f'latest.{os.getpid()}'
        link.symlink_to(record.name)
        link.replace(root / 'latest.json')
        run_id = None

        def save(state, detail):
            tmp = record.with_suffix('.tmp')
            tmp.write_text(json.dumps(dict(sha=sha, state=state, step='publication_monitor', detail=detail,
                                           run_id=run_id, updated_at=datetime.datetime.now(datetime.timezone.utc).isoformat())))
            tmp.replace(record)

        save('running', 'Starting release publisher')
        try:
            output = subprocess.check_output(command, text=True, timeout=8*3600, start_new_session=True)
            match = re.search(r'https://github\.com/1jehuang/jcode/actions/runs/(\d+)', output)
            run_id = match[1] if match else None
            snapshot = snapshot_command(command)
            for _ in range(480):
                try:
                    state, detail = probe(sha, run_id, snapshot=snapshot)
                except (subprocess.SubprocessError, OSError, ValueError, KeyError) as error:
                    state, detail = 'waiting', f'GitHub check unavailable: {type(error).__name__}'
                save(state, detail)
                if state != 'waiting':
                    return
                time.sleep(60)
            save('timed_out', f'Public release not confirmed: {detail}')
        except (subprocess.SubprocessError, OSError) as error:
            save('failed', f'Publisher failed: {type(error).__name__}, exit {getattr(error, "returncode", None)}')


if __name__ == '__main__':
    main(sys.argv[1], sys.argv[2:])
