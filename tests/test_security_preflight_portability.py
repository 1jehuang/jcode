"""Run the tracked-file scan with macOS's system Bash and disposable files."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


class SecurityPreflightTests(unittest.TestCase):
    def test_bash3_scans_complete_tracked_paths(self):
        source = Path(__file__).resolve().parents[1] / "scripts/security_preflight.sh"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            shutil.copyfile(source, root / "scripts/security_preflight.sh")
            script = root / "scripts/security_preflight.sh"
            script.write_text(script.read_text().replace(
                "/tmp/jcode-secret-scan.txt", str(root / "secret-scan.txt")))
            names = ["source with spaces", "source\twith\nnewlines"]
            for name in names:
                (root / name).write_text("fixture")
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            subprocess.run(["git", "-C", str(root), "add", "--", *names], check=True)
            binaries = root / "bin"
            binaries.mkdir()
            for name, script in {
                "rg": '#!/usr/bin/env python3\nimport json, os, pathlib, sys\npathlib.Path(os.environ["SCAN_ARGS"]).write_text(json.dumps(sys.argv[1:]))\nsys.exit(1)\n',
                "cargo": "#!/bin/sh\nexit 0\n",
                "cargo-audit": "#!/bin/sh\nexit 0\n",
            }.items():
                path = binaries / name
                path.write_text(script)
                path.chmod(0o755)
            output = root / "scan-args.json"
            result = subprocess.run(
                ["/bin/bash", str(root / "scripts/security_preflight.sh"), "--strict"],
                env={**os.environ, "PATH": f"{binaries}:{os.environ['PATH']}", "SCAN_ARGS": str(output)},
                capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertTrue(output.exists(), result.stdout + result.stderr)
            arguments = json.loads(output.read_text())
            self.assertEqual(arguments[-len(names):], sorted(names))

    def test_bash3_scan_selection_and_exit_status(self):
        source = Path(__file__).resolve().parents[1] / "scripts/security_preflight.sh"
        secret = "AKIA" + "A" * 16
        for scanner in ("rg", "grep"):
            with self.subTest(scanner=scanner), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                (root / "scripts").mkdir()
                script = root / "scripts/security_preflight.sh"
                script.write_text(source.read_text().replace(
                    "/tmp/jcode-secret-scan.txt", str(root / "secret-scan.txt")))
                subprocess.run(["git", "init", "-q", str(root)], check=True)
                binaries = root / "bin"
                binaries.mkdir()
                tools = ["git", "dirname", "find", "grep", "cat", "rm"]
                if scanner == "rg":
                    tools.append("rg")
                for tool in tools:
                    executable = shutil.which(tool)
                    self.assertIsNotNone(executable, tool)
                    (binaries / tool).symlink_to(executable)
                for name, body in {
                    "cargo": '#!/bin/sh\nexit "${FIXTURE_AUDIT_EXIT:-0}"\n',
                    "cargo-audit": "#!/bin/sh\nexit 0\n",
                }.items():
                    path = binaries / name
                    path.write_text(body)
                    path.chmod(0o755)
                env = {**os.environ, "PATH": str(binaries), "FIXTURE_AUDIT_EXIT": "0"}

                def scan(**overrides):
                    return subprocess.run(
                        ["/bin/bash", str(script), "--strict"],
                        env={**env, **overrides}, capture_output=True, text=True, timeout=30,
                    )

                names = ["source with spaces", "source\twith\nnewlines", "-leading-dash"]
                excluded = ["Cargo.lock"] + ["fixture." + suffix for suffix in
                    ("snap", "png", "jpg", "jpeg", "gif", "svg", "pdf", "woff", "woff2", "ttf")]
                for name in names:
                    (root / name).write_text("fixture")
                for name in [*excluded, "untracked-secret"]:
                    (root / name).write_text(secret)
                result = scan()
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                subprocess.run(["git", "-C", str(root), "add", "--", *excluded], check=True)
                result = scan()
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                subprocess.run(["git", "-C", str(root), "add", "--", *names], check=True)
                result = scan()
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

                (root / names[0]).write_text(secret)
                result = scan()
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("potential secret material detected", result.stderr)
                (root / names[0]).write_text("fixture")

                script.chmod(0o666)
                result = scan()
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("world-writable files detected", result.stderr)
                script.chmod(0o644)
                result = scan(FIXTURE_AUDIT_EXIT="17")
                self.assertEqual(result.returncode, 17, result.stdout + result.stderr)

                errors = root / "error-bin"
                errors.mkdir()
                failure = errors / scanner
                failure.write_text("#!/bin/sh\nexit 2\n")
                failure.chmod(0o755)
                result = scan(PATH=f"{errors}:{binaries}")
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("secret scan failed to execute", result.stderr)


if __name__ == "__main__":
    unittest.main()
