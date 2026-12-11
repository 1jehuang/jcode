"""Exercise the Linux release workflow's shell gates without publishing anything."""
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import textwrap
import unittest

WORKFLOW = (Path(__file__).resolve().parents[1] / '.github/workflows/selfdev-linux.yml').read_text()
ARCHIVE = 'jcode-linux-x86_64.tar.gz'
VERIFY = 'Verify exact master commit'
INSPECT = 'Resolve semver tag, skip completed releases, resume interrupted drafts'
PUBLISH = 'Publish Linux release'


def script(name, workflow=WORKFLOW):
    # Bound the lookup to one step so a renamed or non-shell step cannot silently
    # execute a later step's script. No YAML dependency is needed for literal runs.
    steps = re.split(r'^      - ', workflow, flags=re.MULTILINE)[1:]
    matches = [step for step in steps
               if re.search(r'^(?:name: |        name: )' + re.escape(name) + r'$', step, re.MULTILINE)]
    if len(matches) != 1:
        raise ValueError(f'Expected exactly one workflow step named {name!r}, found {len(matches)}')
    match = re.search(r'^        run: \|\n((?:          [^\n]*\n|\n)+)', matches[0], re.MULTILINE)
    if match is None:
        raise ValueError(f'Workflow step {name!r} has no literal shell run block')
    return textwrap.dedent(match[1])


class LinuxSelfdevTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.git('init', '-qb', 'master')
        (self.root / 'Cargo.toml').write_text('[package]\nversion = "1.3.5"\n')
        self.git('add', 'Cargo.toml')
        self.git('commit', '-qm', 'master')
        self.sha = self.git('rev-parse', 'HEAD')
        self.tag = 'v1.3.5'
        self.env = {**os.environ, 'PATH': f'{self.root}:{os.environ["PATH"]}',
                    'GITHUB_OUTPUT': str(self.root / 'output'), 'GH_TOKEN': 'test',
                    'GITHUB_REPOSITORY': 'owner/repo', 'GITHUB_API_URL': 'https://invalid.example',
                    'GITHUB_SHA': self.sha, 'ARCHIVE': ARCHIVE, 'RUNNER_TEMP': str(self.root),
                    'SHA': self.sha, 'TAG': self.tag}

    def git(self, *args):
        return subprocess.check_output(['git', '-c', 'user.name=test', '-c', 'user.email=t@example.com',
                                        *args], cwd=self.root, text=True).strip()

    def step(self, name, **env):
        result = subprocess.run(['bash', '-c', script(name)], cwd=self.root, capture_output=True,
                                text=True, env={**self.env, **env})
        self.diagnostics = result.stdout + result.stderr
        return result.returncode

    def mock(self, name, body):
        path = self.root / name
        path.write_text('#!/bin/bash\nset -euo pipefail\n' + body)
        path.chmod(0o755)

    def mock_lookup(self):
        self.mock('curl', '''case "${@: -1}" in
  */releases\\?per_page=100) cat "$RUNNER_TEMP/releases.json" ;;
  */releases/tags/*) echo "${@: -1}" > "$RUNNER_TEMP/lookup-url"; echo "$STATUS" ;;
  *) exit 1 ;;
esac
''')
        (self.root / 'releases.json').write_text('[]')

    def assert_build(self, tag, build, **env):
        output = self.root / 'output'
        output.unlink(missing_ok=True)
        self.assertEqual(self.step(INSPECT, **env), 0, self.diagnostics)
        self.assertEqual(output.read_text(), f'tag={tag}\nbuild={str(build).lower()}\n')
        self.assertTrue((self.root / 'lookup-url').read_text().strip().endswith('/tags/' + tag))

    def test_shell_extraction_fails_closed(self):
        with self.assertRaisesRegex(ValueError, 'exactly one'):
            script('Renamed step')
        fixture = '      - name: Not shell\n        uses: example/action@v1\n' + WORKFLOW
        with self.assertRaisesRegex(ValueError, 'no literal shell'):
            script('Not shell', fixture)
        with self.assertRaisesRegex(ValueError, 'found 2'):
            script(VERIFY, WORKFLOW + WORKFLOW)
        self.assertNotIn('curl', script(VERIFY))

    def test_accepts_exact_master_commit_only(self):
        self.git('checkout', '-qb', 'side')
        self.git('commit', '-qm', 'unreachable', '--allow-empty')
        self.git('tag', 'not-a-commit', self.git('rev-parse', 'HEAD:Cargo.toml'))
        invalids = [self.git('rev-parse', 'HEAD'), self.sha[:9], 'master', 'a' * 40,
                    '--help', self.git('rev-parse', 'not-a-commit')]
        for invalid in invalids:
            with self.subTest(sha=invalid):
                self.assertNotEqual(self.step(VERIFY, SHA=invalid), 0, self.diagnostics)
        self.assertEqual(self.step(VERIFY), 0, self.diagnostics)
        # An exact existing tag is valid for the interrupted-draft retry path.
        self.git('tag', self.tag, self.sha)
        self.assertEqual(self.step(VERIFY), 0, self.diagnostics)

    def test_inspection(self):
        self.mock_lookup()
        self.git('tag', self.tag)
        assets = [{'name': name, 'size': 10, 'state': 'uploaded'} for name in [ARCHIVE, 'SHA256SUMS']]
        release = dict(tag_name=self.tag, target_commitish=self.sha, draft=False, prerelease=False, assets=assets)
        cases = [('404', {}, True), ('403', {}, None), ('200', {}, False),
                 ('200', {'assets': assets[:1]}, None), ('200', {'prerelease': True}, None),
                 ('200', {'tag_name': 'v9.9.9'}, None),
                 ('200', {'assets': [dict(asset, size=0) for asset in assets]}, None),
                 ('200', {'assets': [dict(asset, state='new') for asset in assets]}, None),
                 ('200', {'draft': True}, True),
                 ('200', {'draft': True, 'target_commitish': 'master'}, None)]
        for status, changes, build in cases:
            with self.subTest(status=status, changes=changes):
                (self.root / 'release.json').write_text(json.dumps({**release, **changes}))
                if build is not None:
                    self.assert_build(self.tag, build, STATUS=status)
                else:
                    (self.root / 'output').unlink(missing_ok=True)
                    self.assertNotEqual(self.step(INSPECT, STATUS=status), 0, self.diagnostics)
                    self.assertFalse((self.root / 'output').exists())

    def test_semver_allocation_and_draft_reuse(self):
        self.mock_lookup()
        self.assert_build('v1.3.0', True, STATUS='404')
        self.git('tag', 'v1.3.9')
        self.git('tag', 'v1.3.10')
        self.git('tag', 'v1.3.99-preview.1')
        self.git('tag', 'v9.9.99')
        self.git('commit', '-qm', 'next', '--allow-empty')
        sha = self.git('rev-parse', 'HEAD')
        self.assert_build('v1.3.11', True, SHA=sha, STATUS='404')
        draft = dict(tag_name='v1.3.12', target_commitish=sha, draft=True, prerelease=False, assets=[])
        unrelated = [dict(draft, tag_name='v1.3.13', target_commitish=self.sha),
                     dict(draft, tag_name='v1.3.14', prerelease=True),
                     dict(draft, tag_name='v1.3.15', draft=False)]
        (self.root / 'releases.json').write_text(json.dumps(unrelated + [draft]))
        (self.root / 'release.json').write_text(json.dumps(draft))
        self.assert_build('v1.3.12', True, SHA=sha, STATUS='200')
        # A recovered draft must never move an existing tag from another commit.
        self.git('tag', 'v1.3.12', self.sha)
        self.assertNotEqual(self.step(INSPECT, SHA=sha, STATUS='200'), 0, self.diagnostics)

    def prepare_publication(self):
        dist = self.root / 'dist'
        dist.mkdir()
        (self.root / 'scripts').symlink_to(Path(__file__).resolve().parents[1] / 'scripts')
        (dist / ARCHIVE).write_bytes(b'test')
        (dist / 'SHA256SUMS').write_bytes(subprocess.check_output(['sha256sum', ARCHIVE], cwd=dist))
        self.mock('gh', '''echo "$*" >> "$RUNNER_TEMP/calls"
case "$1 $2" in
  'release view')
    if [[ $5 == body ]]; then
      [[ $MODE != new ]] || exit 1
      cat "$RUNNER_TEMP/body"
    else cat "$RUNNER_TEMP/status"; fi ;;
  'api --paginate') : ;;
  'release upload') : ;;
  'release create'|'release edit')
    op=$2
    while [[ $# -gt 0 ]]; do
      if [[ $1 == --notes-file ]]; then cp "$2" "$RUNNER_TEMP/$op-notes"; exit; fi
      shift
    done
    exit 1 ;;
  *) exit 1 ;;
esac
''')

    def test_draft_retry_and_latest_stable_publication(self):
        self.prepare_publication()
        for mode in ['new', 'draft', 'legacy-draft', 'published', 'prerelease', 'wrong-target']:
            with self.subTest(mode=mode):
                saved = 'Original description\n\n## Highlights\n\n- Original highlight\n'
                (self.root / 'body').write_text(saved if mode != 'legacy-draft' else 'Old description')
                calls = self.root / 'calls'
                calls.write_text('')
                status = dict(isDraft=mode != 'published', isPrerelease=mode == 'prerelease',
                              targetCommitish='master' if mode == 'wrong-target' else self.sha)
                (self.root / 'status').write_text(json.dumps(status))
                result = self.step(PUBLISH, MODE=mode, GH_REPO='owner/repo', RELEASE_NOTES='Fresh highlights')
                log = calls.read_text().splitlines()
                allowed = mode in ['new', 'draft', 'legacy-draft']
                self.assertEqual(result == 0, allowed, self.diagnostics)
                if not allowed:
                    self.assertFalse(any('release upload' in line or 'release edit' in line for line in log))
                    continue
                self.assertEqual(any('release create' in line for line in log), mode == 'new')
                published = (self.root / 'edit-notes').read_text()
                if mode == 'draft':
                    self.assertEqual(published, saved)
                else:
                    self.assertIn('## Highlights\n\n- Fresh highlights', published)
                if mode == 'new':
                    self.assertEqual(published, (self.root / 'create-notes').read_text())
                    self.assertIn(f'release create {self.tag} --target {self.sha} --draft --prerelease=false --latest=false', log[2])
                self.assertIn(f'release upload {self.tag}', log[-2])
                self.assertIn('--draft=false --prerelease=false --latest', log[-1])
                self.assertNotIn('--latest=false', log[-1])

    def test_corrupt_archive_never_calls_release_api(self):
        self.prepare_publication()
        (self.root / 'dist' / ARCHIVE).write_bytes(b'corrupt')
        self.assertNotEqual(self.step(PUBLISH, MODE='new'), 0, self.diagnostics)
        self.assertFalse((self.root / 'calls').exists())


if __name__ == '__main__':
    unittest.main()
