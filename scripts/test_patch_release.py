"""Exercise patch receipts with isolated real Git remotes. No network writes."""
from contextlib import redirect_stdout
import fcntl
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import patch_release as worker
from test_quick_release import FAKE_GH, MANDATORY_JOBS


git = worker.git


class PatchTests(unittest.TestCase):
    def setUp(self):
        self.base = Path(self.enterContext(tempfile.TemporaryDirectory(dir=os.getenv('JCODE_SCRATCH_DIR'))))
        self.root = self.base / 'queue'
        self.events = self.root / 'events'
        self.events.mkdir(parents=True)
        self.local = self.base / 'local'
        self.origin = self.base / 'origin.git'
        self.enterContext(patch.dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1',
                                    GIT_AUTHOR_NAME='Fixture', GIT_AUTHOR_EMAIL='test@example.invalid',
                                    GIT_COMMITTER_NAME='Fixture', GIT_COMMITTER_EMAIL='test@example.invalid',
                                    PYTHONDONTWRITEBYTECODE='1', GIT_ALLOW_PROTOCOL='file'))
        self.enterContext(redirect_stdout(io.StringIO()))
        git(self.base, 'init', '--quiet', '--bare', '-b', 'master', self.origin)
        git(self.base, 'init', '--quiet', '-b', 'master', self.local)
        git(self.local, 'remote', 'add', 'origin', self.origin)
        (self.local / 'Cargo.toml').write_text('[package]\nname = "jcode"\nversion = "1.2.2"\n')
        (self.local / 'Cargo.lock').write_text('version = 4\n[[package]]\nname = "jcode"\nversion = "1.2.2"\n'
                                              '[[package]]\nname = "another"\nversion = "1.2.2"\n')
        (self.local / 'changelog').mkdir()
        (self.local / 'changelog/index.json').write_text('{"entries": [{"version": "1.2.2"}]}')
        scripts = self.local / 'scripts'
        scripts.mkdir()
        for name in ('remote_release.py', 'quick-release.sh', 'check_release_ci.py', 'watch_release_run.sh'):
            shutil.copy2(Path(__file__).with_name(name), scripts / name)
        (scripts / 'verify_public_release.py').write_text(
            'import sys,os,pathlib\nassert sys.argv[1:] == ["v1.2.3", "--repo", "1jehuang/jcode", "--sha", os.environ["EXPECTED_SHA"]]\n'
            'pathlib.Path(os.environ["DOWNLOADED"]).touch()\n')
        git(self.local, 'add', '.')
        git(self.local, 'commit', '-qm', 'Baseline')
        git(self.local, 'tag', 'v1.2.2')
        git(self.local, 'commit', '-q', '--allow-empty', '-m', 'Fix the mouse cursor')
        self.rev = git(self.local, 'rev-parse', 'HEAD')
        git(self.local, 'push', '-q', 'origin', 'master', '--tags')
        self.enterContext(patch.object(worker, 'ORIGIN', str(self.origin)))
        self.latest = 'v1.2.2'
        self.drafts = []
        self.enterContext(patch.object(worker.ci, 'gh_api', self.api))
        self.driver = self.enterContext(patch.object(worker, 'driver', side_effect=self.simulate))

    def api(self, endpoint, paginated=False):
        if endpoint.endswith('/releases/latest'):
            return dict(tag_name=self.latest, draft=False, prerelease=False)
        self.assertTrue(paginated and endpoint.endswith('/releases?per_page=100'))
        return [[], self.drafts]

    def simulate(self, tree, action, *args):
        self.assertFalse(git(tree, 'status', '--porcelain'))
        if action == 'preflight':
            return
        self.assertEqual(action, 'publish')
        tag, automatic, flag, sha = args
        self.assertEqual(automatic, '--auto-patch')
        self.assertEqual(flag, '--sha')
        self.assertEqual(sha, git(tree, 'rev-parse', 'HEAD'))
        self.assertEqual(tag, worker.package(tree, 'HEAD'))
        self.assertTrue(worker.contains(self.origin, sha, 'master'))
        if not git(tree, 'tag', '--list', tag):
            git(tree, 'tag', '-a', '-m', tag, tag, sha)
            git(tree, 'push', '-q', 'origin', f'refs/tags/{tag}')
        self.latest = tag

    def queue(self, number=1, kind='selfdev', revision=None, notes=''):
        key = f'{kind}-{number:032x}'
        event = dict(id=key, kind=kind, revision=revision or self.rev, notes=notes, created_us=number)
        worker.atomic_json(self.events / (key + '.json'), event)
        return self.root / 'status' / (key + '.json')

    def test_each_success_gets_one_patch_including_rebuild_and_gateway_at_same_sha(self):
        (self.local / 'secret').write_text('private')
        first = self.queue(notes='An improvement @everyone')
        second = self.queue(2, 'gateway', self.rev[:9])
        third = self.queue(3)
        for _ in range(4):
            worker.tick(self.root)
        self.assertEqual([json.loads(p.read_text())['tag'] for p in (first, second, third)],
                         ['v1.2.3', 'v1.2.4', 'v1.2.5'])
        self.assertFalse(worker.pending(self.root))
        self.assertEqual(git(self.origin, 'rev-list', '--count', f'{self.rev}..master'), '3')
        self.assertEqual(git(self.local, 'status', '--porcelain'), '?? secret')
        self.assertEqual(git(self.local, 'rev-parse', 'HEAD'), self.rev)
        self.assertIn('＠everyone', git(self.origin, 'show', 'v1.2.3:changelog/v1.2.3.json'))
        self.assertEqual(set(git(self.origin, 'diff', '--name-only', self.rev, 'v1.2.3').splitlines()),
                         {'Cargo.toml', 'Cargo.lock', 'changelog/index.json', 'changelog/v1.2.3.json'})
        lock = worker.tomllib.loads(git(self.origin, 'show', 'master:Cargo.lock'))
        self.assertEqual([p['version'] for p in lock['package']], ['1.2.5', '1.2.2'])

    def test_unpushed_source_waits_without_starving_eligible_events(self):
        git(self.local, 'commit', '-q', '--allow-empty', '-m', 'Not yet public')
        local = git(self.local, 'rev-parse', 'HEAD')
        waiting = self.queue(revision=local)
        self.queue(2, 'gateway', self.rev[:9])
        worker.tick(self.root)
        self.assertEqual(json.loads(waiting.read_text())['state'], 'waiting')
        self.assertEqual(self.latest, 'v1.2.3')
        git(self.local, 'pull', '--no-rebase', '--no-edit', '-q', 'origin', 'master')
        git(self.local, 'push', '-q', 'origin', 'master')
        worker.tick(self.root)
        self.assertEqual(json.loads(waiting.read_text())['state'], 'verified')
        self.assertTrue(worker.contains(self.origin, local, 'v1.2.4'))

    def test_no_push_on_preflight_failure_or_competing_worker(self):
        result = self.queue()
        with (self.root / 'worker.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            worker.tick(self.root)
            self.assertFalse(result.exists())
        self.driver.side_effect = subprocess.CalledProcessError(1, 'preflight')
        with self.assertRaises(subprocess.CalledProcessError):
            worker.tick(self.root)
        worker.tick(self.root)
        self.driver.assert_called_once()
        self.assertEqual(git(self.origin, 'rev-parse', 'master'), self.rev)
        self.assertEqual(json.loads(result.read_text())['state'], 'blocked')
        self.driver.side_effect = self.simulate
        git(self.local, 'commit', '-q', '--allow-empty', '-m', 'Fix preflight')
        git(self.local, 'push', '-q', 'origin', 'master')
        worker.tick(self.root)
        self.assertEqual(self.latest, 'v1.2.3')

    def test_draft_newer_tag_and_wrong_origin_fail_closed(self):
        self.queue()
        self.drafts.append(dict(tag_name='v1.2.3'))
        with self.assertRaisesRegex(worker.ci.Rejected, 'reserved'):
            worker.tick(self.root)
        self.drafts.clear()
        git(self.origin, 'tag', 'v1.2.10', 'master')
        with self.assertRaisesRegex(ValueError, 'newer stable tag'):
            worker.tick(self.root)
        git(self.root / 'source.git', 'remote', 'set-url', '--push', 'origin', 'other')
        with self.assertRaisesRegex(ValueError, 'canonical'):
            worker.tick(self.root)
        self.driver.assert_not_called()

    def test_restart_after_uncertain_metadata_push_and_then_after_publication(self):
        result = self.queue(2)
        def lose_response(repo, *args):
            value = git(repo, *args)
            if args[0] == 'push':
                raise TimeoutError('push acknowledged late')
            return value
        with patch.object(worker, 'git', lose_response), self.assertRaises(TimeoutError):
            worker.tick(self.root)
        pinned = git(self.origin, 'rev-parse', 'master')
        self.queue(1, 'gateway')  # an older journal receipt arrived during the outage
        def disconnect(*args):
            self.simulate(*args)
            raise TimeoutError('watch disconnected')
        self.driver.side_effect = disconnect
        with self.assertRaises(TimeoutError):
            worker.tick(self.root)
        self.driver.side_effect = self.simulate
        worker.tick(self.root)
        self.assertEqual(json.loads(result.read_text())['state'], 'verified')
        self.assertEqual(git(self.origin, 'rev-parse', 'master'), pinned)
        self.assertEqual(git(self.origin, 'rev-parse', 'v1.2.3^{}'), pinned)
        worker.tick(self.root)
        self.assertEqual(self.latest, 'v1.2.4')

    def test_real_driver_red_ci_then_fix_same_version_and_verify_tag(self):
        # Stub GitHub, not the driver's exact-SHA checks, tag creation or watcher.
        gh = self.base / 'gh'
        gh.write_text(FAKE_GH)
        gh.chmod(0o755)
        config = self.base / 'ci.json'
        downloaded = self.base / 'downloaded'
        scenario = 'failure'
        def release(tree, *args):
            if args[0] == 'preflight':
                return
            config.write_text(json.dumps(dict(scenario=scenario, sha=args[-1], jobs=MANDATORY_JOBS,
                                              repository=worker.REPO)))
            env = dict(os.environ, PATH=f'{self.base}:{os.environ["PATH"]}', TEST_CI_CONFIG=str(config),
                       TEST_GH_LOG=str(self.base / 'gh.log'), TEST_CONFIRMATION_MARKER=str(self.base / 'marker'),
                       DOWNLOADED=str(downloaded), EXPECTED_SHA=args[-1])
            subprocess.run([sys.executable, 'scripts/remote_release.py', *args], cwd=tree, env=env,
                           check=True, timeout=25, capture_output=True, text=True)
        self.driver.side_effect = release
        state = self.queue()
        with self.assertRaises(worker.ci.Rejected) as failure:
            worker.tick(self.root)
        self.assertIn('non-success conclusion: failure', str(failure.exception))
        self.assertIn('rerun ALL jobs', json.loads(state.read_text())['detail'])
        self.assertFalse(git(self.origin, 'tag', '--list', 'v1.2.3'))
        git(self.local, 'pull', '--ff-only', '-q', 'origin', 'master')
        git(self.local, 'commit', '-q', '--allow-empty', '-m', 'Repair CI')
        git(self.local, 'push', '-q', 'origin', 'master')
        scenario = 'success'
        with patch.object(worker.ci, 'latest_source_run', return_value={'status': 'completed', 'conclusion': 'failure'}):
            worker.tick(self.root)
        self.assertTrue(downloaded.exists())
        self.assertEqual(git(self.origin, 'rev-parse', 'v1.2.3^{}'), git(self.local, 'rev-parse', 'HEAD'))
        self.assertEqual(json.loads(state.read_text())['state'], 'verified')


if __name__ == '__main__':
    unittest.main()
