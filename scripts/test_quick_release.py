#!/usr/bin/env python3
"""Exercise the real release entry point with isolated Git remotes and fake CI.

No GitHub writes, Rust builds, or network requests are made.
Run: python3 scripts/test_quick_release.py
"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
TAG = "v1.2.3"
MANDATORY_JOBS = (
    "Build & Test (ubuntu-latest)",
    "Build & Test (macos-latest)",
    "Build & Test (windows-latest)",
    "Windows ARM64 Release Configuration",
    "Linux Release Build",
)
FAKE_GH = r'''#!/usr/bin/env python3
import json
import os
from pathlib import Path
import subprocess
import sys

args = sys.argv[1:]
config = json.loads(Path(os.environ["TEST_CI_CONFIG"]).read_text())
scenario = config["scenario"]
with open(os.environ["TEST_GH_LOG"], "a") as log:
    log.write(json.dumps(args) + "\n")
dispatched = Path(os.environ['TEST_CI_CONFIG']).with_suffix('.requested')
if args[:2] == ['workflow', 'run']:
    assert args == ['workflow', 'run', 'ci.yml', '--repo', '1jehuang/jcode', '--ref', 'master']
    assert scenario in ('need_ci', 'moving_head', 'dispatch_error', 'dispatched_red')
    assert not dispatched.exists()
    if scenario == 'dispatch_error':
        sys.exit(1)
    dispatched.touch()
    sys.exit(0)
if args[:2] == ["repo", "view"]:
    if scenario == "repo_error":
        sys.exit(1)
    print(config.get("repository", "owner/repo"))
    sys.exit(0)
if args[:2] == ["run", "view"]:
    assert args[2] == '234' and os.environ['GH_REPO'] == '1jehuang/jcode'
    print('completed failure' if scenario == 'release_failed' else 'completed success')
    sys.exit(0)
if args[0] == "release":
    if args[1] == "view" and "--json" in args:
        print("false" if scenario == "public_release" else "true")
    sys.exit(0)
if args[0] != "api":
    sys.exit("Unexpected gh command: " + repr(args))
if scenario == "api_error":
    sys.exit(1)
endpoint = args[1]
if endpoint.endswith('/releases/latest'):
    print(json.dumps({'tag_name': 'v1.2.2', 'draft': False, 'prerelease': False}))
    sys.exit(0)
if endpoint.endswith('/releases?per_page=100'):
    print(json.dumps([[{'tag_name': 'v1.2.3'}]] if scenario == 'reserved_draft' else [[]]))
    sys.exit(0)
if endpoint.endswith('/git/ref/heads/master'):
    moved = scenario == 'old_head' or (scenario == 'moving_head' and dispatched.exists())
    print(json.dumps({'object': {'sha': 'b' * 40 if moved else config['sha']}}))
    sys.exit(0)
run = dict(id=100, run_number=10, run_attempt=1, head_sha=config["sha"],
           event="push", head_branch="master", path=".github/workflows/ci.yml",
           status="completed", conclusion="success")
if dispatched.exists() and ('/workflows/ci.yml/' in endpoint or '/runs/100' in endpoint):
    run.update(event='workflow_dispatch', head_repository={'full_name': '1jehuang/jcode'})
    if scenario == 'dispatched_red':
        run['conclusion'] = 'failure'
if scenario == "failure":
    run["conclusion"] = "failure"
elif scenario == "pending":
    run.update(status="in_progress", conclusion=None)
elif scenario == "other_sha":
    run["head_sha"] = "b" * 40
elif scenario == "pull_request":
    run["event"] = "pull_request"
if '/workflows/release.yml/runs?branch=' in endpoint:
    assert 'branch=v1.2.3&event=push' in endpoint
    print(json.dumps([{'workflow_runs': [run] if scenario == 'deleted_tag' else []}]))
elif "/workflows/release.yml/runs?" in endpoint:
    assert f'head_sha={config["sha"]}&event=push' in endpoint
    run.update(id=234, path='.github/workflows/release.yml', head_branch='v1.2.3')
    print(json.dumps([{'workflow_runs': [run]}]))
elif endpoint.endswith('/runs/234'):
    run.update(id=234, path='.github/workflows/release.yml', head_branch='v1.2.3')
    if scenario == 'attempt_changed' and Path(os.environ['DOWNLOADED']).exists():
        run.update(run_attempt=2)
    print(json.dumps(run))
elif '/runs/234/attempts/1/jobs?' in endpoint:
    def job(name, *steps):
        return dict(name=name, status='completed', conclusion='success', run_id=234,
                    head_sha=config['sha'], run_attempt=1,
                    steps=[dict(name=s, conclusion='success') for s in steps])
    final = job('Finalize release', 'Verify staged assets before publication',
                'Publish completed release', 'Verify public assets and exact source provenance',
                'Smoke test public Linux installer in an isolated home')
    mac = [job(f'Build ({arch}-apple-darwin)', 'Package binary', 'Publish asset to release')
           for arch in ('x86_64', 'aarch64')]
    win = job('Sign and publish Windows assets', 'Determine signing mode',
              'Authenticode-sign Windows binaries', 'Verify signatures and package Windows assets',
              'Publish Windows assets to release')
    if scenario == 'no_smoke':
        final['steps'][-1]['conclusion'] = 'skipped'
    if scenario == 'wrong_attempt':
        final['run_attempt'] = 2
    if scenario == 'no_package':
        mac[0]['steps'][0]['conclusion'] = 'skipped'
    if scenario in ('undisclosed', 'unsigned'):
        win['steps'][1]['conclusion'] = 'skipped'
    print(json.dumps([{'jobs': [final, win, *mac]}]))
elif endpoint.endswith('/releases/tags/v1.2.3'):
    print(json.dumps({'body': 'Windows executables are **unsigned**. WINDOWS_SIGNING_REQUIRED=false'
                      if scenario == 'unsigned' else ''}))
elif "/workflows/ci.yml/runs?" in endpoint:
    missing = scenario in ('missing', 'need_ci', 'old_head', 'moving_head', 'dispatch_error', 'dispatched_red')
    if scenario == 'delayed_index':
        missing = 'head_sha=' in endpoint
        run.update(event='workflow_dispatch', head_repository={'full_name': '1jehuang/jcode'},
                   status='queued', conclusion=None)
    page = {"workflow_runs": [] if missing and not dispatched.exists() else [run]}
    assert ('--paginate' in args) == ('head_sha=' in endpoint)
    print(json.dumps([page] if '--paginate' in args else page))
elif "/jobs?" in endpoint:
    jobs = [dict(name=name, status="completed", conclusion="success")
            for name in config["jobs"]]
    if scenario == "missing_job":
        jobs.pop()
    elif scenario == "failed_job":
        jobs[-1]["conclusion"] = "failure"
    print(json.dumps([{"jobs": jobs}]))
else:
    marker = Path(os.environ["TEST_CONFIRMATION_MARKER"])
    if marker.exists():
        if scenario == "head_changed":
            subprocess.run(["git", "commit", "--allow-empty", "-m", "Concurrent change"],
                           check=True, stdout=subprocess.DEVNULL)
        elif scenario == "local_tag_changed":
            subprocess.run(["git", "tag", "-f", "v1.2.3", "HEAD^"],
                           check=True, stdout=subprocess.DEVNULL)
        elif scenario == "rerun":
            run["run_attempt"] = 2
        elif scenario == "dirty_during_ci":
            with open("Cargo.toml", "a") as manifest:
                manifest.write("# Concurrent source change\n")
    marker.touch()
    print(json.dumps(run))
'''


class QuickReleaseTests(unittest.TestCase):
    def setUp(self):
        scratch = os.environ.get("JCODE_SCRATCH_DIR")
        self.temp = tempfile.TemporaryDirectory(prefix="quick-release-test-", dir=scratch)
        self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name)
        self.repo = self.base / "source"
        self.origin = self.base / "origin.git"
        self.repo.mkdir()
        (self.repo / "scripts").mkdir()
        for name in ("quick-release.sh", "check_release_ci.py"):
            shutil.copy2(ROOT / "scripts" / name, self.repo / "scripts" / name)
        (self.repo / "Cargo.toml").write_text('[package]\nname = "release-fixture"\nversion = "1.2.3"\n')
        self.git("init", "-b", "master")
        self.git("config", "user.name", "Release Fixture")
        self.git("config", "user.email", "fixture@example.invalid")
        self.git("config", "commit.gpgsign", "false")
        self.git("config", "tag.gpgsign", "false")
        self.git("add", "scripts", "Cargo.toml")
        self.git("commit", "-m", "Initial fixture")
        self.git("commit", "--allow-empty", "-m", "Release metadata")
        self.sha = self.git("rev-parse", "HEAD").stdout.strip()
        subprocess.run(["git", "init", "--bare", str(self.origin)], check=True,
                       capture_output=True, text=True)
        self.git("remote", "add", "origin", str(self.origin))
        self.git("push", "origin", "master")
        fake_bin = self.base / "bin"
        fake_bin.mkdir()
        fake_gh = fake_bin / "gh"
        fake_gh.write_text(FAKE_GH)
        fake_gh.chmod(0o755)
        self.config = self.base / "ci.json"
        self.log = self.base / "gh.jsonl"
        self.env = dict(os.environ, PATH=f"{fake_bin}:{os.environ['PATH']}",
                        TEST_CI_CONFIG=str(self.config), TEST_GH_LOG=str(self.log),
                        TEST_CONFIRMATION_MARKER=str(self.base / "confirmed"))

    def git(self, *args, check=True):
        return subprocess.run(["git", *args], cwd=self.repo, check=check,
                              capture_output=True, text=True)

    def release(self, scenario="success", *options, mode="--remote"):
        Path(self.env["TEST_CONFIRMATION_MARKER"]).unlink(missing_ok=True)
        self.config.write_text(json.dumps(dict(scenario=scenario, sha=self.sha,
                                               jobs=MANDATORY_JOBS)))
        return subprocess.run(["bash", "scripts/quick-release.sh", *([mode] if mode else []), *options, TAG],
                              cwd=self.repo, env=self.env, capture_output=True,
                              text=True, timeout=10)

    def prepare_standard(self):
        """Stub only binary builders/signing, retaining the actual staging path."""
        self.env["HOME"] = str(self.base)
        fake_bin = self.base / "bin"
        programs = {
            "cargo": "mkdir -p target/aarch64-apple-darwin/release\nprintf fixture > target/aarch64-apple-darwin/release/jcode\n",
            "docker": "exit 0\n",
            "rcodesign": "exit 0\n",
            "file": "echo 'ELF 64-bit Mach-O 64-bit'\n",
            "aarch64-apple-darwin23.5-clang": "exit 0\n",
        }
        for name, body in programs.items():
            program = fake_bin / name
            program.write_text("#!/bin/sh\nset -eu\n" + body)
            program.chmod(0o755)
        (self.repo / ".gitignore").write_text("target/\n")
        builder = self.repo / "scripts/build_linux_compat.sh"
        builder.write_text('#!/bin/sh\nset -eu\nprintf "#!/bin/sh\\n" > "$1/jcode-linux-x86_64"\nprintf fixture > "$1/jcode-linux-x86_64.bin"\n(cd "$1" && tar czf jcode-linux-x86_64.tar.gz jcode-linux-x86_64 jcode-linux-x86_64.bin)\n')
        builder.chmod(0o755)
        self.git("add", ".gitignore", "scripts/build_linux_compat.sh")
        self.git("commit", "-m", "Local build fixtures")
        self.sha = self.git("rev-parse", "HEAD").stdout.strip()

    def assert_no_tag(self):
        self.assertNotEqual(self.git("show-ref", "--verify", f"refs/tags/{TAG}",
                                     check=False).returncode, 0)
        result = self.git("ls-remote", "--tags", "origin", f"refs/tags/{TAG}")
        self.assertEqual(result.stdout, "")

    def test_green_exact_sha_pushes_verified_annotated_tag(self):
        result = self.release()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.git("rev-parse", f"refs/tags/{TAG}^{{commit}}").stdout.strip(), self.sha)
        self.assertEqual(self.git("cat-file", "-t", f"refs/tags/{TAG}").stdout.strip(), "tag")
        self.assertIn(self.sha, self.git("ls-remote", "--tags", "origin", f"refs/tags/{TAG}^{{}}").stdout)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertEqual(calls[0], ["repo", "view", str(self.origin), "--json", "nameWithOwner", "--jq", ".nameWithOwner"])
        self.assertIn(f"head_sha={self.sha}&per_page=100", calls[1][1])
        self.assertIn("/attempts/1/jobs?", calls[3][1])
        self.assertIn("AUTHORIZED", result.stdout)

    def follow_release(self, scenario):
        # Keep the actual gate, annotated tag push, workflow lookup and watcher.
        # The verifier's download/hash behavior has a separate fixture suite.
        scripts = self.repo / 'scripts'
        if not (scripts / 'remote_release.py').exists():
            for name in ('remote_release.py', 'watch_release_run.sh'):
                shutil.copy2(ROOT / 'scripts' / name, scripts / name)
            (scripts / 'verify_public_release.py').write_text(
                'import os, sys, subprocess\n'
                'assert sys.argv[1:] == ["v1.2.3", "--repo", "1jehuang/jcode", "--sha", os.environ["EXPECTED_SHA"]]\n'
                'open(os.environ["DOWNLOADED"], "w").close()\n'
                'if os.environ["REMOVE_FIXTURE_TAG"] == "1":\n'
                '    subprocess.run(["git", "--git-dir", os.environ["TEST_ORIGIN"], "update-ref", "-d", "refs/tags/v1.2.3"], check=True)\n'
                'sys.exit(int(os.environ["FAIL_DOWNLOAD"]))\n')
            self.git('add', 'scripts')
            self.git('commit', '-m', 'Release monitor fixture')
            self.git('push', 'origin', 'master')
            self.sha = self.git('rev-parse', 'HEAD').stdout.strip()
        self.config.write_text(json.dumps(dict(scenario=scenario, sha=self.sha,
                                               jobs=MANDATORY_JOBS, repository='1jehuang/jcode')))
        marker = self.base / 'downloaded'
        marker.unlink(missing_ok=True)
        return subprocess.run(['python3', 'scripts/remote_release.py', 'publish', TAG, '--sha', self.sha],
                              cwd=self.repo, text=True, capture_output=True, timeout=12,
                              env=dict(self.env, PYTHONDONTWRITEBYTECODE='1', EXPECTED_SHA=self.sha,
                                       DOWNLOADED=str(marker), TEST_ORIGIN=str(self.origin),
                                       REMOVE_FIXTURE_TAG=str(int(scenario == 'lost_tag')),
                                       FAIL_DOWNLOAD=str(int(scenario == 'bad_download'))))

    def test_release_driver_refuses_deleted_tag_and_redirected_push(self):
        result = self.follow_release('deleted_tag')
        self.assertIn('Do not retag', result.stderr)
        self.assert_no_tag()
        self.git('remote', 'set-url', '--push', 'origin', str(self.base / 'different.git'))
        for result in (self.follow_release('success'), self.release()):
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('push URL', result.stderr)
            self.assert_no_tag()

    def test_release_requests_missing_ci_once_and_verifies_publication(self):
        result = self.follow_release('need_ci')
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('VERIFIED:', result.stdout)
        self.assertNotIn('CI advisory, not blocking', result.stdout + result.stderr)
        self.assertEqual(self.log.read_text().count('["workflow", "run"'), 1)

    def test_rejected_dispatch_or_moving_source_never_tags(self):
        # A red dispatched run is advisory now and is covered by the driver test below.
        for scenario in ('old_head', 'dispatch_error', 'moving_head'):
            with self.subTest(scenario=scenario):
                self.config.with_suffix('.requested').unlink(missing_ok=True)
                self.log.unlink(missing_ok=True)
                result = self.follow_release(scenario)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertEqual(self.log.read_text().count('["workflow", "run"'), int(scenario != 'old_head'))
                self.assert_no_tag()

    def test_manual_request_reuses_running_finished_and_failed_ci_without_tagging(self):
        for scenario in ('pending', 'success', 'failure', 'delayed_index', 'need_ci', 'need_ci'):
            with self.subTest(scenario=scenario):
                self.config.write_text(json.dumps(dict(scenario=scenario, sha=self.sha)))
                result = subprocess.run(['python3', str(ROOT / 'scripts/remote_release.py'),
                                         'request-ci', '--sha', self.sha], cwd=self.repo,
                                        env=self.env, capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual(self.log.read_text().count('["workflow", "run"'), int(scenario == 'need_ci'))
                self.assert_no_tag()

    def test_release_driver_rechecks_tag_after_downloads(self):
        result = self.follow_release('lost_tag')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('is missing or no longer points to', result.stderr)
        self.assertNotIn('VERIFIED:', result.stdout)

    def test_release_driver_discloses_unsigned_windows_override(self):
        result = self.follow_release('unsigned')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('Windows UNSIGNED', result.stdout)

    def test_release_driver_tags_despite_red_ci(self):
        # Maintainer policy: red CI is advisory. The driver warns and continues to
        # tagging. Dirty checkouts are still rejected by check_checkout().
        for scenario in ('failure', 'failed_job', 'dispatched_red'):
            with self.subTest(scenario=scenario):
                self.setUp()
                result = self.follow_release(scenario)
                self.assertIn('CI advisory, not blocking', result.stdout + result.stderr)
                self.assertIn(self.sha, self.git('ls-remote', '--tags', 'origin', f'refs/tags/{TAG}^{{}}').stdout)

    def test_release_driver_resumes_existing_tag_and_requires_publication_proofs(self):
        for scenario in ('release_failed', 'no_smoke', 'no_package', 'undisclosed',
                         'wrong_attempt', 'attempt_changed', 'bad_download', 'success'):
            with self.subTest(scenario=scenario):
                result = self.follow_release(scenario)
                self.assertEqual(result.returncode == 0, scenario == 'success', result.stdout + result.stderr)
                self.assertEqual('VERIFIED: v1.2.3' in result.stdout, scenario == 'success')
                self.assertIn(self.sha, self.git('ls-remote', '--tags', 'origin', f'refs/tags/{TAG}^{{}}').stdout)
                if scenario != 'release_failed':
                    self.assertIn('No new workflow was triggered', result.stdout)

    def test_ci_outcome_never_blocks_but_repo_errors_do(self):
        for scenario in ("missing", "pending", "failure", "other_sha", "pull_request",
                         "missing_job", "failed_job", "api_error", "rerun"):
            with self.subTest(scenario=scenario):
                self.setUp()
                result = self.release(scenario)
                self.assertEqual(result.returncode, 0, result.stderr)
        self.setUp()
        result = self.release("repo_error")
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assert_no_tag()

    def test_failed_ci_still_pushes_existing_local_tag(self):
        self.git("tag", "-a", TAG, "-m", TAG)
        result = self.release("failure")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("CI advisory, not blocking", result.stderr)
        self.assertNotEqual(self.git("ls-remote", "--tags", "origin", f"refs/tags/{TAG}").stdout, "")

    def test_wrong_committed_package_version_never_tags(self):
        manifest = self.repo / "Cargo.toml"
        manifest.write_text(manifest.read_text().replace("1.2.3", "1.2.2"))
        self.git("add", "Cargo.toml")
        self.git("commit", "-m", "Wrong version")
        self.sha = self.git("rev-parse", "HEAD").stdout.strip()
        result = self.release()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not match requested tag", result.stderr)
        self.assert_no_tag()
        self.assertFalse(self.log.exists())

    def test_remote_checks_committed_version_not_dirty_manifest(self):
        manifest = self.repo / "Cargo.toml"
        manifest.write_text(manifest.read_text().replace("1.2.3", "9.9.9"))
        result = self.release()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.git("rev-parse", f"refs/tags/{TAG}^{{commit}}").stdout.strip(), self.sha)

    def test_red_ci_is_advisory_for_existing_remote_tag(self):
        self.git("tag", "-a", TAG, "-m", TAG)
        self.git("push", "origin", f"refs/tags/{TAG}")
        result = self.release("failure")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("CI advisory, not blocking", result.stderr)

    def test_existing_green_tag_is_idempotent(self):
        self.git("tag", "-a", TAG, "-m", TAG)
        self.git("push", "origin", f"refs/tags/{TAG}")
        result = self.release()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("already exists at the CI-verified commit", result.stdout)

    def test_conflicting_local_or_remote_tag_rejected(self):
        self.git("tag", "-a", TAG, "HEAD^", "-m", TAG)
        result = self.release()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("different commit", result.stderr)
        self.git("push", "origin", f"refs/tags/{TAG}")
        self.git("tag", "-d", TAG)
        result = self.release()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Remote tag", result.stderr)

    def test_remote_lookup_error_fails_closed(self):
        self.git("remote", "set-url", "origin", str(self.base / "missing.git"))
        result = self.release()
        self.assertNotEqual(result.returncode, 0)
        self.assertNotEqual(self.git("show-ref", "--verify", f"refs/tags/{TAG}", check=False).returncode, 0)
        self.assertFalse(self.log.exists())

    def test_head_change_during_ci_never_creates_or_pushes_tag(self):
        result = self.release("head_changed")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("HEAD changed during CI preflight", result.stderr)
        self.assert_no_tag()

    def test_explicit_source_tags_verified_ancestor_not_newer_head(self):
        manifest = self.repo / "Cargo.toml"
        manifest.write_text(manifest.read_text().replace("1.2.3", "9.9.9"))
        self.git("add", "Cargo.toml")
        self.git("commit", "-m", "Unrelated next release")
        newer = self.git("rev-parse", "HEAD").stdout.strip()
        result = self.release("success", "--source-commit", self.sha)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.git("rev-parse", f"{TAG}^{{commit}}").stdout.strip(), self.sha)
        self.assertEqual(self.git("rev-parse", "HEAD").stdout.strip(), newer)
        self.assertIn(self.sha, self.git("ls-remote", "--tags", "origin", f"refs/tags/{TAG}^{{}}").stdout)

    def test_explicit_source_remains_immutable_when_head_moves_during_ci(self):
        result = self.release("head_changed", "--source-commit", self.sha)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotEqual(self.git("rev-parse", "HEAD").stdout.strip(), self.sha)
        self.assertEqual(self.git("rev-parse", f"{TAG}^{{commit}}").stdout.strip(), self.sha)

    def test_explicit_source_ci_is_advisory(self):
        # Every CI outcome is advisory by maintainer policy: never blocks the tag.
        for scenario in ("failure", "pending", "other_sha", "pull_request", "failed_job", "rerun"):
            with self.subTest(scenario=scenario):
                self.setUp()
                result = self.release(scenario, "--source-commit", self.sha)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_explicit_source_rejects_mutable_short_missing_and_non_commit_inputs(self):
        self.git("tag", "-a", "source-fixture", "-m", "Annotated object")
        tag_object = self.git("rev-parse", "source-fixture").stdout.strip()
        for source in ("HEAD", self.sha[:12], "", "f" * 40, tag_object):
            with self.subTest(source=source):
                result = self.release("success", "--source-commit", source)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assert_no_tag()

    def test_explicit_source_requires_remote_mode(self):
        result = self.release("success", "--source-commit", self.sha, mode="--fast-local")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("requires --remote", result.stderr)
        self.assert_no_tag()

    def test_explicit_source_must_be_ancestor_of_current_branch(self):
        self.git("checkout", "--orphan", "unrelated")
        self.git("commit", "-m", "Unrelated source")
        result = self.release("success", "--source-commit", self.sha)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("must be an ancestor", result.stderr)
        self.assert_no_tag()

    def test_explicit_source_rejects_conflicting_existing_tag(self):
        self.git("tag", "-a", TAG, "HEAD^", "-m", TAG)
        result = self.release("success", "--source-commit", self.sha)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("different commit", result.stderr)
        self.assertEqual(self.git("ls-remote", "--tags", "origin", f"refs/tags/{TAG}").stdout, "")

    def test_local_tag_change_during_ci_is_not_pushed(self):
        self.git("tag", "-a", TAG, "-m", TAG)
        result = self.release("local_tag_changed")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Local tag changed during CI preflight", result.stderr)
        self.assertEqual(self.git("ls-remote", "--tags", "origin", f"refs/tags/{TAG}").stdout, "")

    def test_same_named_branch_does_not_change_push_target(self):
        self.git("branch", TAG, "HEAD^")
        result = self.release()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.git("ls-remote", "--heads", "origin", f"refs/heads/{TAG}").stdout, "")

    def test_remote_dry_run_rejected_before_ci_or_tag(self):
        result = self.release("success", "--dry-run")
        self.assertNotEqual(result.returncode, 0)
        self.assert_no_tag()
        self.assertFalse(self.log.exists())

    def test_all_packaging_modes_stage_only_and_use_shared_gate(self):
        script = (ROOT / "scripts/quick-release.sh").read_text()
        self.assertNotIn("--draft=false", script)
        self.assertEqual(script.count("    tag_and_push\n"), 3)
        self.assertIn("\ntag_and_push\n", script)
        self.assertIn('gh release view "$VERSION" --json isDraft --jq .isDraft', script)
        self.assertIn("Refusing to replace published assets", script)

    def test_standard_green_release_stages_without_publishing(self):
        self.prepare_standard()
        result = self.release(mode="")
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertTrue(any(call[:2] == ["release", "upload"] for call in calls))
        self.assertFalse(any("--draft=false" in call for call in calls))
        self.assertIn("every required platform asset", result.stdout)

    def test_standard_dirty_source_rejected_before_tagging(self):
        self.prepare_standard()
        with (self.repo / "Cargo.toml").open("a") as manifest:
            manifest.write("# Local edit\n")
        result = self.release(mode="")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("requires a clean working tree", result.stderr)
        self.assert_no_tag()

    def test_standard_dirty_source_during_ci_never_tags_or_uploads(self):
        self.prepare_standard()
        result = self.release("dirty_during_ci", mode="")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("working tree changed during CI preflight", result.stderr)
        self.assert_no_tag()
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertFalse(any(call[0] == "release" for call in calls))

    def test_standard_staging_never_overwrites_public_release(self):
        self.prepare_standard()
        result = self.release("public_release", mode="")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Refusing to replace published assets", result.stderr)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertFalse(any(call[:2] in (["release", "upload"], ["release", "edit"]) for call in calls))


if __name__ == "__main__":
    unittest.main()
