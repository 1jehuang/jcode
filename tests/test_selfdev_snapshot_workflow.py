"""Exercise the snapshot release boundary without credentials or network."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

from test_selfdev_linux_workflow import script

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = (ROOT / '.github/workflows/selfdev-snapshot.yml').read_text()
STATE = ROOT / 'scripts/selfdev_snapshot_state.sh'
ARCHIVES = ['jcode-linux-x86_64.tar.gz', 'jcode-macos-aarch64.tar.gz']


class SnapshotTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.env = dict(os.environ, PATH=f'{tmp.name}:{os.environ["PATH"]}',
                        RUNNER_TEMP=tmp.name, GH_REPO='owner/repo', RELEASE_NOTES='$(false)',
                        GITHUB_OUTPUT=str(self.root / 'output'))
        self.git('init', '-qb', 'master')
        self.git('remote', 'add', 'origin', str(self.root))
        (self.root / 'Cargo.toml').write_text('[package]\nversion="1.3.2"\n')
        self.git('add', '.')
        self.git('commit', '-qm', 'fixture')
        self.sha = self.git('rev-parse', 'HEAD')
        self.env.update(SHA=self.sha, GITHUB_SHA=self.sha)
        self.tag = f'selfdev-{self.sha}'
        (self.root / 'scripts').mkdir()
        shutil.copy(STATE, self.root / 'scripts')
        self.mock('''case "$1 $2" in
          'release view') if [[ -f "$RUNNER_TEMP/state" ]]; then cat "$RUNNER_TEMP/state"; else echo 'release not found' >&2; exit 1; fi;;
          *) echo "$*" >> "$RUNNER_TEMP/writes"; exit 1;;
        esac''')

    def mock(self, body):
        gh = self.root / 'gh'
        gh.write_text('#!/bin/bash\nset -eu\n' + body)
        gh.chmod(0o755)

    def git(self, *args):
        return subprocess.check_output(['git', '-c', 'user.name=test', '-c', 'user.email=test@test', *args],
                                       cwd=self.root, text=True).strip()

    def shell(self, command, **env):
        return subprocess.run(['bash', '-c', command], env={**self.env, **env}, cwd=self.root,
                              capture_output=True, text=True)

    def state(self, **props):
        release = dict(tagName=self.tag, targetCommitish=self.sha, isDraft=False, isPrerelease=True,
                       assets=[dict(name=n, size=2, state='uploaded') for n in ARCHIVES + ['SHA256SUMS']])
        (self.root / 'state').write_text(json.dumps({**release, **props}))

    def test_master_ancestry_and_identity(self):
        verify = script('Verify exact master commit', WORKFLOW)
        self.git('checkout', '-qb', 'side')
        self.git('commit', '--allow-empty', '-qm', 'side')
        for bad in ['master', self.sha[:8], self.git('rev-parse', 'HEAD'), self.git('rev-parse', 'HEAD:Cargo.toml')]:
            self.assertNotEqual(self.shell(verify, SHA=bad).returncode, 0)
        result = self.shell(verify)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.root / 'output').read_text(), 'state=missing\nversion=v1.3.2-selfdev.1\n')

    def test_retry_is_read_only_and_rejects_conflicts(self):
        publish = script('Publish verified snapshot', WORKFLOW)
        self.git('tag', self.tag)
        self.state()
        self.assertEqual(self.shell(publish).returncode, 0)
        for change in [dict(targetCommitish='master'), dict(isPrerelease=False), dict(assets=[]), dict(tagName='v1.2.3')]:
            self.state(**change)
            self.assertNotEqual(self.shell(publish).returncode, 0)
        self.state(isDraft=True)
        self.assertEqual(self.shell(f'bash {STATE}').stdout.strip(), 'draft')
        self.git('commit', '--allow-empty', '-qm', 'different')
        self.git('tag', '-f', self.tag)
        self.assertNotEqual(self.shell(publish).returncode, 0)
        self.assertFalse((self.root / 'writes').exists())

    def test_only_publish_after_digest_validation(self):
        dist = self.root / 'dist'
        dist.mkdir()
        for n in ARCHIVES:
            (dist / n).write_bytes(n.encode())
        self.state(isDraft=True)
        self.mock('''case "$1 $2" in
          'release view') if [[ "$*" == *databaseId* ]]; then echo 42; elif [[ -e "$RUNNER_TEMP/state" ]]; then cat "$RUNNER_TEMP/state"; else echo 'release not found' >&2; exit 1; fi;;
          'release create') mv "$RUNNER_TEMP/draft" "$RUNNER_TEMP/state"; printf '%s\n' "$@" > "$RUNNER_TEMP/create";;
          'release upload') ;;
          'api repos/owner/repo/releases/42') cat "$RUNNER_TEMP/remote";;
          'release edit') echo "$*" > "$RUNNER_TEMP/writes";;
          *) exit 1;;
        esac''')
        remote = dict(draft=True, prerelease=True, tag_name=self.tag, target_commitish=self.sha, assets=[])
        publish = script('Publish verified snapshot', WORKFLOW)
        (self.root / 'remote').write_text(json.dumps(remote))
        self.assertNotEqual(self.shell(publish).returncode, 0)
        self.assertFalse((self.root / 'writes').exists())
        for n in ARCHIVES + ['SHA256SUMS']:
            data = (dist / n).read_bytes()
            remote['assets'].append(dict(name=n, size=len(data), digest='sha256:'+hashlib.sha256(data).hexdigest(), state='uploaded'))
        (self.root / 'remote').write_text(json.dumps(remote))
        (self.root / 'state').rename(self.root / 'draft')
        result = self.shell(publish)
        self.assertEqual(result.returncode, 0, result.stderr)
        args = (self.root / 'create').read_text().splitlines()
        self.assertEqual(args[2:8], [self.tag, '--target', self.sha, '--draft', '--prerelease', '--latest=false'])
        self.assertIn('--draft=false --prerelease --latest=false', (self.root / 'writes').read_text())
        self.assertIn('$(false)', (self.root / 'snapshot-notes.md').read_text())

    def test_api_errors_are_not_missing_releases(self):
        self.mock('echo "HTTP 403" >&2; exit 1')
        self.assertNotEqual(self.shell(f'bash {STATE}').returncode, 0)

    def test_publish_requires_verified_smoke_tested_build_not_full_ci(self):
        # Every selfdev build must ship a prerelease. Master CI lint debt must not block it.
        self.assertIn('needs: [verify, build]', WORKFLOW)
        self.assertNotIn('check_release_ci.py', WORKFLOW)
        self.assertNotIn('--preview', WORKFLOW)
        self.assertEqual(WORKFLOW.count('contents: write'), 1)


if __name__ == '__main__':
    unittest.main()
