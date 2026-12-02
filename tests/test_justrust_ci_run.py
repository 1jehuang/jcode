# Purpose: Unit tests for scripts/justrust_ci_run.sh.
"""Unit tests for scripts/justrust_ci_run.sh."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / 'scripts/justrust_ci_run.sh'


class JustrustCiRunTest(unittest.TestCase):
    def _make_stub(self, directory: Path, name: str, out_file: Path):
        stub = directory / name
        stub.write_text(
            f'#!/bin/sh\nprintf "%s:%s\\n" "{name}" "$*" >> "{out_file}"\n',
            encoding='utf-8',
        )
        stub.chmod(0o755)

    def test_uses_hosted_justrust_when_api_key_present(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out = root / 'calls.log'
            self._make_stub(root, 'justrust', out)
            self._make_stub(root, 'cargo', out)
            env = dict(os.environ, PATH=f'{root}:{os.environ["PATH"]}', JCODE_API_KEY='test-key')
            subprocess.check_call(
                ['bash', str(SCRIPT), 'clippy', '--locked', '--all-targets', '--', '-D', 'warnings'],
                env=env,
            )
            self.assertEqual(
                out.read_text().strip(),
                'justrust:clippy --remote --locked --all-targets -- -D warnings',
            )

    def test_falls_back_to_cargo_without_api_key(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out = root / 'calls.log'
            self._make_stub(root, 'justrust', out)
            self._make_stub(root, 'cargo', out)
            env = dict(os.environ, PATH=f'{root}:{os.environ["PATH"]}')
            env.pop('JCODE_API_KEY', None)
            subprocess.check_call(
                ['bash', str(SCRIPT), 'check', '--locked', '--all-targets'],
                env=env,
            )
            self.assertEqual(
                out.read_text().strip(),
                'cargo:check --locked --all-targets',
            )

    def test_disable_env_forces_cargo_fallback(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out = root / 'calls.log'
            self._make_stub(root, 'justrust', out)
            self._make_stub(root, 'cargo', out)
            env = dict(
                os.environ,
                PATH=f'{root}:{os.environ["PATH"]}',
                JCODE_API_KEY='test-key',
                JUSTRUST_CI_DISABLE='1',
            )
            subprocess.check_call(
                ['bash', str(SCRIPT), 'test', '--locked', '-p', 'jcode-sdk'],
                env=env,
            )
            self.assertEqual(
                out.read_text().strip(),
                'cargo:test --locked -p jcode-sdk',
            )

    def test_routes_macos_target_to_hosted_macos_platform(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out = root / 'calls.log'
            self._make_stub(root, 'justrust', out)
            self._make_stub(root, 'cargo', out)
            env = dict(os.environ, PATH=f'{root}:{os.environ["PATH"]}', JCODE_API_KEY='test-key')
            subprocess.check_call(
                ['bash', str(SCRIPT), 'build', '--locked', '--release', '--target', 'aarch64-apple-darwin'],
                env=env,
            )
            self.assertEqual(
                out.read_text().strip(),
                'justrust:build --remote --host-platform=macos --locked --release --target aarch64-apple-darwin',
            )

    def test_platform_routing_handles_equals_and_respects_argument_separator(self):
        cases = (
            (['--target=aarch64-apple-darwin'], '--host-platform=macos '),
            (['--', '--target=aarch64-apple-darwin'], ''),
            (['--', '--target', 'aarch64-apple-darwin'], ''),
            (['--target=x86_64-unknown-linux-gnu'], ''),
        )
        for args, platform in cases:
            with self.subTest(args=args), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                out = root / 'calls.log'
                self._make_stub(root, 'justrust', out)
                self._make_stub(root, 'cargo', out)
                env = dict(os.environ, PATH=f'{root}:{os.environ["PATH"]}',
                           JCODE_API_KEY='test-key', JUSTRUST_CI_DISABLE='0')
                subprocess.check_call(['bash', str(SCRIPT), 'test', *args], env=env)
                self.assertEqual(out.read_text().strip(),
                                 f'justrust:test --remote {platform}{" ".join(args)}')

    def test_hosted_build_bounds_compilers_and_requires_private_source_mirror(self):
        for override in (None, '2'):
            with self.subTest(jobs=override), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                stub = root / 'justrust'
                stub.write_text('#!/bin/sh\nprintf "%s:%s" "$CARGO_BUILD_JOBS" '
                                '"$JUSTRUST_HOSTED_MIRROR_ISOLATION"\n')
                stub.chmod(0o755)
                env = dict(os.environ, PATH=f'{root}:{os.environ["PATH"]}',
                           JCODE_API_KEY='test-key', JUSTRUST_CI_DISABLE='0',
                           JUSTRUST_HOSTED_MIRROR_ISOLATION='0')
                env.pop('CARGO_BUILD_JOBS', None)
                if override is not None:
                    env['CARGO_BUILD_JOBS'] = override
                output = subprocess.check_output(['bash', str(SCRIPT), 'build', '--locked'],
                                                 env=env, text=True)
                self.assertEqual(output, f'{override or "1"}:1')

    def test_hosted_failure_is_fatal_without_local_fallback(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out = root / 'calls.log'
            self._make_stub(root, 'cargo', out)
            stub = root / 'justrust'
            stub.write_text('#!/bin/sh\nexit 137\n')
            stub.chmod(0o755)
            env = dict(os.environ, PATH=f'{root}:{os.environ["PATH"]}',
                       JCODE_API_KEY='test-key', JUSTRUST_CI_DISABLE='0')
            result = subprocess.run(['bash', str(SCRIPT), 'build', '--locked'], env=env)
            self.assertEqual(result.returncode, 137)
            self.assertFalse(out.exists(), 'hosted failure must not fall back to local Cargo')


if __name__ == '__main__':
    unittest.main()
