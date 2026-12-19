#!/usr/bin/env python3
"""Drain one maintainer patch receipt through the normal, exact-SHA release driver."""
import argparse
import contextlib
from datetime import datetime, timezone
import fcntl
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import tomllib

import check_release_ci as ci
from collect_gateway_patches import atomic_json
from remote_release import REPO, require_open_patch
from selfdev_release_highlights import bullets

ORIGIN = f'https://github.com/{REPO}.git'
MASTER = 'refs/heads/master'
VERSION = re.compile(r'v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)')
DEFAULT_ROOT = Path(os.environ.get('JCODE_HOME', Path.home() / '.jcode')) / 'patch-releases'


def require(ok, message):
    if not ok:
        raise ValueError(message)


def git(repo, *args):
    timeout = 1200 if args[0] == 'fetch' else 300
    return subprocess.check_output(['git', '-C', repo, *args], text=True, timeout=timeout).strip()


def contains(repo, commit, tip):
    result = subprocess.run(['git', '-C', repo, 'merge-base', '--is-ancestor', commit, tip],
                            timeout=60)
    require(result.returncode in (0, 1), 'Cannot verify commit ancestry')
    return result.returncode == 0


def pending(root):
    events = []
    for path in (root / 'events').glob('*.json'):
        data = json.loads(path.read_text())
        kind = data['kind']
        require(kind in ('gateway', 'selfdev') and path.stem == data['id']
                and re.fullmatch(kind + r'-[a-f0-9]{32,64}', path.stem)
                and re.fullmatch(r'[a-f0-9]{7,40}', data['revision'])
                and (kind == 'gateway' or len(data['revision']) == 40)
                and type(data['created_us']) is int and isinstance(data['notes'], str),
                f'Invalid patch event: {path.name}')
        receipt = root / 'status' / path.name
        status = json.loads(receipt.read_text()) if receipt.exists() else {}
        if status.get('state') != 'verified':
            events.append((data, status))
    # A late arriving older event must not take over a version already in flight.
    return sorted(events, key=lambda pair: (not pair[1].get('metadata'), pair[0]['created_us'], pair[0]['id']))


def fetch(root):
    # Never run a release in the developer's checkout, or push its local commits.
    repo = root / 'source.git'
    if not repo.exists():
        git(root, 'init', '--bare', '-q', '-b', 'master', repo.name)
        git(repo, 'remote', 'add', 'origin', ORIGIN)
    require(git(repo, 'rev-parse', '--is-bare-repository') == 'true'
            and git(repo, 'remote', 'get-url', '--all', 'origin') == ORIGIN
            and git(repo, 'remote', 'get-url', '--all', '--push', 'origin') == ORIGIN,
            'Expected the isolated canonical release mirror')
    git(repo, 'fetch', '--quiet', '--no-tags', 'origin', f'{MASTER}:{MASTER}', 'refs/tags/v*:refs/tags/v*')
    return repo, git(repo, 'rev-parse', MASTER)


@contextlib.contextmanager
def checkout(repo, commit):
    with tempfile.TemporaryDirectory(dir=repo.parent) as scratch:
        path = Path(scratch) / 'candidate'
        git(repo, 'worktree', 'add', '--detach', '--quiet', path, commit)
        try:
            yield path
        finally:
            # Only this private, disposable checkout is owned by the worker.
            git(repo, 'worktree', 'remove', '--force', path)


def version(tag):
    match = VERSION.fullmatch(tag)
    require(match, f'Not a stable version: {tag}')
    return tuple(map(int, match.groups()))


def next_tag(repo, head):
    last = package(repo, head)
    major, minor, patch = version(last)
    tags = git(repo, 'tag', '--list', 'v*').splitlines()
    require(last in tags and max(version(t) for t in tags if VERSION.fullmatch(t)) == version(last),
            'A newer stable tag is not yet published, or the latest tag is missing')
    require(contains(repo, f'refs/tags/{last}^{{commit}}', head), 'Latest release is not on master')
    tag = f'v{major}.{minor}.{patch + 1}'
    require_open_patch(tag)
    return last, tag


def package(repo, sha):
    return 'v' + tomllib.loads(git(repo, 'show', f'{sha}:Cargo.toml'))['package']['version']


def prepare(tree, event, source, last, tag):
    """Only version metadata and public highlights. Never use local diffs or build reasons."""
    manifest = tree / 'Cargo.toml'
    lock = tree / 'Cargo.lock'
    before = tomllib.loads(lock.read_text())
    for path, prefix in ((manifest, r'\[package\]\n'), (lock, r'\[\[package\]\]\n')):
        # Limit the edit to the root package, not one of its dependencies.
        pattern = rf'(?m)^({prefix}name = "jcode"\nversion = "){re.escape(last[1:])}"$'
        text, count = re.subn(pattern, rf'\g<1>{tag[1:]}"', path.read_text())
        require(count == 1, f'Unexpected jcode version in {path.name}')
        path.write_text(text)
    packages = [p for p in before['package'] if p['name'] == 'jcode']
    require(len(packages) == 1, 'Ambiguous jcode lockfile package')
    packages[0]['version'] = tag[1:]
    require(tomllib.loads(lock.read_text()) == before, 'Unexpected dependency changes')

    day = datetime.now(timezone.utc).date().isoformat()
    highlights = bullets(event['notes']) or bullets(git(tree, 'log', '--no-merges', '-8',
                                                       '--format=%s', f'{last}..HEAD'))
    entry = dict(version=tag[1:], date=day)
    index = tree / 'changelog/index.json'
    history = json.loads(index.read_text())
    require(not any(e['version'] == tag[1:] for e in history['entries']), 'Duplicate changelog entry')
    history['entries'].insert(0, entry)
    index.write_text(json.dumps(history, ensure_ascii=False, indent=2) + '\n')
    notes = index.with_name(f'{tag}.json')
    with notes.open('x') as out:
        body = dict(entry, highlights=[s.removeprefix('- ') for s in highlights]
                    or [f'Rebuild of the verified source at {source[:12]}.'])
        out.write(json.dumps(body, ensure_ascii=False, indent=2) + '\n')
    git(tree, 'add', '--', manifest, lock, index, notes)
    git(tree, 'commit', '-qm', f'Release {tag}', '-m',
        f'Jcode-Patch-Event: {event["id"]}\nJcode-Patch-Source: {source}')
    return git(tree, 'rev-parse', 'HEAD')


def driver(tree, *args):
    subprocess.run([sys.executable, 'scripts/remote_release.py', *args], cwd=tree,
                   stdin=subprocess.DEVNULL, check=True, timeout=13 * 3600)


def resolve(repo, revision, head):
    # Short gateway IDs can become ambiguous. Never substitute the moving tip.
    matches = git(repo, 'rev-parse', '--disambiguate=' + revision).splitlines()
    if len(matches) == 1 and git(repo, 'cat-file', '-t', matches[0]) == 'commit':
        if contains(repo, matches[0], head):
            return matches[0]
    return None


def record(root, event, status, state, detail):
    status.update(id=event['id'], state=state, detail=detail,
                  updated_at=datetime.now(timezone.utc).isoformat())
    print(f'{event["id"]}: {state}: {detail}', flush=True)
    (root / 'status').mkdir(mode=0o700, exist_ok=True)
    atomic_json(root / 'status' / f'{event["id"]}.json', status)
    atomic_json(root / 'latest.json', status)


def process(root, repo, head, event, status, source):
    def update(state, detail):
        record(root, event, status, state, detail)

    def preflight(tree):
        # Advisory only: lint and budget debt must not block releases. Exact-SHA
        # CI still gates compilation, tests and builds.
        try:
            driver(tree, 'preflight')
        except subprocess.CalledProcessError as exc:
            print(f'WARNING: preflight failed (ignored): {(exc.stderr or "").strip()[-300:]}', file=sys.stderr)

    if status.get('preflight_failed') == head and time.time() < status['retry_at']:
        return
    if not status.get('metadata'):
        last, tag = next_tag(repo, head)
        update('preflight', f'Checking {tag} on public master {head}')
        with checkout(repo, head) as tree:
            metadata = prepare(tree, event, source, last, tag)
            preflight(tree)
            # Journal before the network write. A lost push response resumes the
            # same commit instead of allocating another patch for this receipt.
            status.update(tag=tag, metadata=metadata, sha=metadata, base=head, source=source)
            update('prepared', f'{tag} at {metadata}')
    tag = status['tag']
    version(tag)
    metadata = status['metadata']
    require(status['source'] == source and contains(repo, source, metadata)
            and f'Jcode-Patch-Event: {event["id"]}' in git(repo, 'show', '-s', '--format=%B', metadata).splitlines(),
            'Event does not match prepared metadata')
    if not contains(repo, metadata, head):
        require(not status.get('pushed'), 'Published metadata missing from master. Refusing to rewrite it')
        if head != status['base']:
            # A simultaneous maintainer push won. This commit was never accepted.
            status.clear()
            update('retry', 'Master advanced before push. Recalculate against the next fetched head')
            return
        require_open_patch(tag)
        git(repo, 'push', 'origin', f'{metadata}:{MASTER}')
        head = metadata
    status['pushed'] = True
    sha = status['sha']
    remote_tag = git(repo, 'tag', '--list', tag)
    if remote_tag:
        require(git(repo, 'rev-parse', f'refs/tags/{tag}^{{commit}}') == sha,
                f'{tag} already exists at a different SHA. Never retag')
    elif sha != head:
        # Until tagged, always advance to the newest master commit that still
        # carries this release's metadata. The tag's own release.yml is used,
        # so an older pin could run outdated (blocking) release policy.
        # If master moved on to another version, keep the existing pin.
        if (contains(repo, sha, head) and package(repo, head) == tag
                and not git(repo, 'diff', '--name-only', metadata, head, '--',
                            f'changelog/{tag}.json', 'changelog/index.json')):
            update('preflight', f'Rechecking {tag} on updated master {head}')
            with checkout(repo, head) as tree:
                preflight(tree)
            sha = status['sha'] = head
    require(contains(repo, metadata, sha) and contains(repo, sha, head) and package(repo, sha) == tag,
            'Candidate is not the pinned patch on public master')
    update('publishing', f'{tag} at {sha}: waiting for exact-commit CI, tag, builds and verification')
    with checkout(repo, sha) as tree:
        try:
            driver(tree, 'publish', tag, '--auto-patch', '--sha', sha)
        except subprocess.CalledProcessError as exc:
            # A green summary with missing mandatory job evidence (e.g. a partial
            # rerun) blocks every later event. Say exactly how to unblock it.
            raise ci.Rejected(
                f'{tag} at {sha} was not published. If its CI run shows success, rerun ALL jobs '
                f'(not only failed ones) on that commit, or push a fix to master so the next '
                f'tick advances to it. Then run patch_release.py run. Driver: {(exc.stderr or "").strip()[-500:]}') from exc
    update('verified', f'{tag} at {sha}: publication and downloads verified')


def tick(root):
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    with (root / 'worker.lock').open('a') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return
        events = pending(root)
        if not events:
            return
        repo, head = fetch(root)
        tags = [t for t in git(repo, 'tag', '--list', 'v*').splitlines() if VERSION.fullmatch(t)]
        newest = max(tags, key=version, default=None)
        for event, status in events:
            source = resolve(repo, event['revision'], head)
            # Collapse the backlog: a release already containing this commit
            # satisfies the event. One release per burst, never a queue of them.
            if (source and newest and not status.get('metadata')
                    and contains(repo, source, f'refs/tags/{newest}^{{commit}}')):
                record(root, event, status, 'verified', f'Included in {newest}')
                continue
            if not source:
                require(not status.get('metadata'), 'Active patch source disappeared')
                record(root, event, status, 'waiting', 'Waiting for the exact commit to reach public master')
                continue
            try:
                process(root, repo, head, event, status, source)
            except (ValueError, OSError, KeyError, subprocess.SubprocessError, ci.Rejected) as exc:
                record(root, event, status, 'blocked', str(exc))
                raise
            return


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, default=DEFAULT_ROOT)
    parser.add_argument('action', choices=('status', 'run'))
    args = parser.parse_args()
    os.umask(0o077)
    os.environ.update(GIT_TERMINAL_PROMPT='0', GH_HOST='github.com', GH_PROMPT_DISABLED='1')
    if args.action == 'run':
        tick(args.root.resolve())
    else:
        for event, status in pending(args.root):
            print(event['id'], event['revision'], status.get('state', 'queued'), status.get('detail', ''))
        last = args.root / 'latest.json'
        if last.exists():
            print('Last update:', last.read_text())


if __name__ == '__main__':
    main()
