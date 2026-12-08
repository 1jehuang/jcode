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


def probe(sha, run_id):
    if run_id:
        run = json.loads(gh('run', 'view', run_id, '--repo', REPO, '--json', 'status,conclusion'))
        if run['status'] == 'completed' and run['conclusion'] != 'success':
            return 'failed', f'Actions run {run_id}: {run["conclusion"]}'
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
            for _ in range(480):
                try:
                    state, detail = probe(sha, run_id)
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
