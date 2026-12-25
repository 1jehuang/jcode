"""Contracts for on-demand release validation and fallible compiler discovery."""
import os
from pathlib import Path
import re
import subprocess
import tempfile
import textwrap
import unittest

ROOT = Path(__file__).resolve().parents[1]


class WorkflowGuardTests(unittest.TestCase):
    def test_npm_duplicate_upload_defers_only_exact_conflict_to_visibility_gate(self):
        workflow = (ROOT / '.github/workflows/publish-typescript-sdk.yml').read_text()
        block = workflow.split('      - name: Publish platform runtime packages\n', 1)[1]
        block = block.split('      - name: Wait for platform runtime registry visibility\n', 1)[0]
        script = textwrap.dedent(block.split('        run: |\n', 1)[1])
        script = script.replace('${{ steps.channel.outputs.tag }}', 'preview')
        for code, message, expected in (
                ('E409', 'Cannot publish over previously staged version "1.2.0-preview.49".', 0),
                ('E409', 'Unrelated conflict', 1),
                ('E404', 'Not authorized', 1)):
            with self.subTest(code=code, message=message), tempfile.TemporaryDirectory() as temp:
                root = Path(temp)
                package = root / 'sdk/npm/runtime'
                package.mkdir(parents=True)
                (package / 'package.json').write_text(
                    '{"name":"@test/runtime","version":"1.2.0-preview.49"}')
                npm = root / 'npm'
                npm.write_text('#!/bin/sh\nif [ "$1" = view ]; then exit 1; fi\n'
                               'echo "npm error code $ERROR_CODE" >&2\n'
                               'echo "$ERROR_MESSAGE" >&2\nexit 1\n')
                npm.chmod(0o755)
                env = {**os.environ, 'PATH': f'{root}:{os.environ["PATH"]}',
                       'ERROR_CODE': code, 'ERROR_MESSAGE': message}
                result = subprocess.run(['/bin/bash', '-eu', '-c', script],
                                        cwd=root, env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)

    def test_sdk_waits_for_runtime_visibility_and_fails_closed(self):
        workflow = (ROOT / '.github/workflows/publish-typescript-sdk.yml').read_text()
        guard = workflow.split('      - name: Wait for platform runtime registry visibility\n', 1)[1]
        guard, publish = guard.split('      - name: Publish with npm provenance\n', 1)
        script = textwrap.dedent(guard.split('        run: |\n', 1)[1])
        self.assertIn('--prefer-online', script)
        for mode in ('retry', 'missing'):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as temp:
                root = Path(temp)
                package = root / 'sdk/npm/runtime'
                package.mkdir(parents=True)
                (package / 'package.json').write_text(
                    '{"name":"@test/runtime","version":"1.2.0-preview.49"}')
                binaries = root / 'bin'
                binaries.mkdir()
                npm = binaries / 'npm'
                npm.write_text('#!/bin/sh\n'
                               'if [ "$VISIBILITY_MODE" = retry ] && [ -f "$MARKER" ]; then\n'
                               '  echo 1.2.0-preview.49\n  exit 0\nfi\n'
                               'touch "$MARKER"\nexit 1\n')
                npm.chmod(0o755)
                sleep = binaries / 'sleep'
                sleep.write_text('#!/bin/sh\nexit 0\n')
                sleep.chmod(0o755)
                env = {**os.environ, 'PATH': f'{binaries}:{os.environ["PATH"]}',
                       'VISIBILITY_MODE': mode, 'MARKER': str(root / 'attempted')}
                result = subprocess.run(['/bin/bash', '-eu', '-c', script],
                                        cwd=root, env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode, 0 if mode == 'retry' else 1, result.stderr)
                self.assertIn('Waiting for registry visibility', result.stdout)
                if mode == 'missing':
                    self.assertIn('refusing to publish SDK', result.stderr)

    def test_preview_dispatches_standalone_trusted_npm_publisher(self):
        workflow = (ROOT / '.github/workflows/preview.yml').read_text()
        publish = workflow.split('\n  publish-sdk:\n', 1)[1].split('\n  announce:', 1)[0]
        self.assertIn('needs: publish', publish)
        self.assertIn('actions: write', publish)
        self.assertIn('gh workflow run publish-typescript-sdk.yml', publish)
        self.assertIn('--ref master', publish)
        self.assertIn('jcode_release_tag=$JCODE_BUILD_SEMVER', publish)
        self.assertNotIn('uses: ./.github/workflows/publish-typescript-sdk.yml', publish)

    def test_hosted_justrust_step_conditions_use_a_boolean_env_flag(self):
        workflow = (ROOT / '.github/workflows/ci.yml').read_text()
        self.assertNotRegex(workflow, r'(?m)^\s+if: .*secrets\.')
        self.assertIn("JCODE_CI_HAS_JUSTRUST: ${{ secrets.JUSTRUST_API_KEY != '' }}", workflow)
        self.assertEqual(workflow.count("if: ${{ env.JCODE_CI_HAS_JUSTRUST == 'true' }}"), 1)
        linux = workflow.split('\n  linux-release:\n', 1)[1].split('\n  build:\n', 1)[0]
        self.assertIn('runs-on: ubuntu-latest', linux)
        self.assertIn("if: ${{ env.JCODE_CI_HAS_JUSTRUST == 'true' }}", linux)
        self.assertIn("if: ${{ env.JCODE_CI_HAS_JUSTRUST != 'true' }}", linux)
        self.assertIn('bash scripts/justrust_ci_run.sh build --locked --release --target x86_64-unknown-linux-gnu', linux)
        self.assertNotIn('continue-on-error:', linux)
        self.assertNotIn('needs:', linux)
        self.assertNotIn('if:', linux.split('    steps:', 1)[0])
        self.assertNotIn('if:', linux.split('- name: Build Linux release', 1)[1])

    def test_debug_cohorts_share_native_cache_and_do_not_wait_for_linux_release(self):
        workflow = (ROOT / '.github/workflows/ci.yml').read_text()
        build = workflow.split('\n  build:\n', 1)[1].split('\n  windows-build-test:', 1)[0]
        self.assertIn('runs-on: ${{ matrix.os }}', build)
        self.assertNotIn('needs:', build)
        self.assertNotIn('justrust_ci_run.sh', build)
        self.assertNotIn('JUSTRUST_API_KEY', build)
        self.assertIn('uses: Swatinem/rust-cache@v2\n        with:', build)
        # Linux links with the stable toolchain's linker; see the no-mold test below.
        self.assertIn("Build macOS release\n        if: runner.os == 'macOS'", build)
        self.assertIn('"$CARGO_BIN" build --locked --release --target ${{ matrix.target }}', build)
        for cohort in ('Compile integration test binaries',
                       'Check shared hosted agent and reverse-worker isolation', 'Run secret-input pty cohort',
                       'Run browser session liveness', 'Run stdin-forwarding cohort',
                       'Run provider matrix tests', 'Run e2e tests'):
            self.assertIn(f'- name: {cohort}', build)
            step = build.split(f'- name: {cohort}', 1)[1].split('\n      - ', 1)[0]
            self.assertIn('test --locked --target ${{ matrix.target }}', step)
        for suite in ('provider_matrix', 'e2e'):
            self.assertIn(f'--test {suite}\n', build)

    def test_native_linux_build_uses_the_toolchain_linker_without_installing_mold(self):
        workflow = (ROOT / '.github/workflows/ci.yml').read_text()
        self.assertNotIn('- name: Install mold linker', workflow)
        # The Linux release build lives in its own job, after its last step.
        linux = workflow.split('\n  linux-release:\n', 1)[1].split('\n  build:\n', 1)[0]
        step = linux.split('      - name: Build Linux release\n', 1)[1]
        script = textwrap.dedent(step.split('        run: |\n', 1)[1])
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            config = root / '.cargo/config.toml'
            config.parent.mkdir()
            original = (ROOT / '.cargo/config.toml').read_text()
            config.write_text(original)
            (root / 'scripts').mkdir()
            (root / 'scripts/justrust_ci_run.sh').write_text(
                (ROOT / 'scripts/justrust_ci_run.sh').read_text())
            git = root / 'git'
            git.write_text('#!/bin/sh\nexit 0\n')
            git.chmod(0o755)
            rustup = root / 'rustup'
            rustup.write_text('#!/bin/sh\nprintf "%s/%s\\n" "$STUB_BIN" "$2"\n')
            rustup.chmod(0o755)
            cargo = root / 'cargo'
            cargo.write_text('#!/bin/sh\nprintf "%s\\n" "$*"\n')
            cargo.chmod(0o755)
            env = {**os.environ, 'PATH': f'{root}:{os.environ["PATH"]}',
                   'STUB_BIN': str(root), 'RUNNER_OS': 'Linux', 'JCODE_API_KEY': '',
                   'CARGO_BUILD_RUSTC_WRAPPER': ''}
            result = subprocess.run(['/bin/bash', '-eu', '-c', script],
                                    cwd=root, env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn('build --locked --release --target x86_64-unknown-linux-gnu',
                          result.stdout)
            self.assertEqual(config.read_text(), original)
        self.assertIn('CARGO_BUILD_RUSTC_WRAPPER: ""', workflow)

    def test_ci_is_dispatch_only_for_the_workflow_commit(self):
        workflows = ROOT / '.github/workflows'
        workflow = (workflows / 'ci.yml').read_text()
        triggers = workflow.split('\non:\n', 1)[1].split('\npermissions:', 1)[0]
        self.assertEqual(re.findall(r'^  (\w+):', triggers, re.M), ['workflow_dispatch'])
        self.assertNotIn('inputs:', triggers)
        self.assertNotRegex(workflow, r'(?m)^ +ref:')
        self.assertFalse((workflows / 'ci-nightly.yml').exists())
        for path in workflows.glob('*.yml'):
            with self.subTest(path=path.name):
                self.assertNotIn('remote_release.py request-ci', path.read_text())

    def test_specialized_validation_is_manual_only(self):
        for name in ('cloud-acceptance', 'session-formal-verification', 'model-routing-proof',
                     'freebsd-smoke', 'release-recovery', 'windows-companion', 'windows-onboarding',
                     'windows-secret-acl', 'windows-transport'):
            with self.subTest(name=name):
                workflow = (ROOT / f'.github/workflows/{name}.yml').read_text()
                triggers = workflow.split('\non:\n', 1)[1].split('\npermissions:', 1)[0]
                self.assertEqual(re.findall(r'^  (\w+):', triggers, re.M), ['workflow_dispatch'])
                if name == 'freebsd-smoke':
                    self.assertIn('      release:', triggers)

    def test_ci_builds_and_tests_cannot_silently_refresh_the_lockfile(self):
        workflow = (ROOT / '.github/workflows/ci.yml').read_text()
        command = re.compile(r'(?:cargo|"\$CARGO_BIN"|"\$\(rustup which cargo\)"|scripts/justrust_ci_run\.sh|justrust) '
                             r'(?:build|check|test|clippy)\b')
        actions = set()
        for line in workflow.splitlines():
            if line.lstrip().startswith('#'):
                continue
            match = command.search(line)
            if match:
                self.assertIn('--locked', line)
                actions.add(match.group().split()[-1])
        self.assertEqual(actions, {'build', 'test', 'check'})
        self.assertIn('git diff --exit-code -- Cargo.lock', workflow)

    def test_arm64_release_graph_is_a_mandatory_native_windows_check(self):
        workflow = (ROOT / '.github/workflows/ci.yml').read_text()
        arm64 = workflow.split('  windows-arm64-check:\n', 1)[1]
        self.assertIn('runs-on: windows-latest', arm64)
        self.assertIn('arch: amd64_arm64', arm64)
        self.assertIn('targets: aarch64-pc-windows-msvc', arm64)
        self.assertIn('JUSTRUST_TOOLCHAIN: system', arm64)
        self.assertIn('JUSTRUST_DISABLE: "1"', arm64)
        self.assertIn('& justrust check --local --locked -p jcode --bins '
                      '--target aarch64-pc-windows-msvc '
                      '--no-default-features --features pdf', arm64)
        self.assertIn('if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }', arm64)
        self.assertNotIn('continue-on-error:', arm64)
        self.assertNotIn('if:', arm64)

    def test_release_ci_has_only_native_jobs_and_no_routine_quality_steps(self):
        workflow = (ROOT / '.github/workflows/ci.yml').read_text()
        jobs = workflow.split('\njobs:\n', 1)[1]
        self.assertCountEqual(re.findall(r'^  ([\w-]+):', jobs, re.M),
                              ['linux-release', 'build', 'windows-build-test', 'windows-arm64-check'])
        for command in ('cargo fmt', 'clippy', 'cargo machete', 'check_warning_budget.sh',
                        'check_code_size_budget.py', 'check_test_size_budget.py',
                        'check_panic_budget.py', 'check_swallowed_error_budget.py'):
            self.assertNotIn(command, jobs)
        windows = jobs.split('  windows-build-test:\n', 1)[1].split('  windows-arm64-check:', 1)[0]
        for step in ('Build release binary', 'Run Windows e2e smoke tests', 'Run Windows lifecycle e2e tests',
                     'Verify built binary launches', 'Run Windows installer lifecycle tests',
                     'Verify installer using local artifact'):
            self.assertIn(f'- name: {step}', windows)

    def test_compiler_lookup_failure_is_not_masked_by_export(self):
        workflow = (ROOT / '.github/workflows/ci.yml').read_text()
        match = re.search(r'^          (RUSTC=.*)\n          (export RUSTC)\n'
                          r'          (CARGO_BIN=.*)\n', workflow, re.MULTILINE)
        self.assertIsNotNone(match, 'compiler discovery must be separate from export')
        fragment = '\n'.join(match.groups()) + '\nprintf should-not-run\n'
        with tempfile.TemporaryDirectory() as temp:
            rustup = Path(temp) / 'rustup'
            rustup.write_text('#!/bin/sh\nexit 17\n')
            rustup.chmod(0o755)
            env = {key: value for key, value in os.environ.items()
                   if not key.startswith('BASH_FUNC_') and key != 'BASH_ENV'}
            env['PATH'] = f'{temp}:{os.environ["PATH"]}'
            result = subprocess.run(['/bin/bash', '-eu', '-c', fragment],
                                    env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 17, result.stderr)
            self.assertNotIn('should-not-run', result.stdout)


if __name__ == '__main__':
    unittest.main()
