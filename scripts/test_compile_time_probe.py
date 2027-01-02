#!/usr/bin/env python3
"""Portable, no-build regression checks for compile_time_probe.sh."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


class CompileTimingProbeTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="compile timing probe ")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        (self.root / "scripts").mkdir()
        self.script = self.root / "scripts/compile_time_probe.sh"
        shutil.copyfile(Path(__file__).with_name("compile_time_probe.sh"), self.script)

    def timing(self, name, mtime):
        path = self.root / "target/cargo-timings" / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("const DURATION = 1.5;\nconst UNIT_DATA = [];\n")
        os.utime(path, (mtime, mtime))
        return path

    def run_probe(self, *args):
        return subprocess.run(
            ["bash", str(self.script), "--skip-build", *map(str, args)],
            text=True, capture_output=True, check=False,
        )

    def test_latest_html_is_selected_by_mtime_with_spaces(self):
        self.timing("cargo-timing-old.html", 1000)
        latest = self.timing("cargo-timing-new with spaces.html", 2000)
        result = self.run_probe()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(str(latest.relative_to(self.root)), result.stdout)
        self.assertIn("cargo timing wall: 1.50s", result.stdout)

    def test_explicit_html_bypasses_discovery(self):
        explicit = self.timing("explicit.html", 1000)
        self.timing("cargo-timing-new.html", 2000)
        result = self.run_probe("--timing-html", explicit)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(str(explicit), result.stdout)

    def test_missing_directory_reports_no_timing(self):
        result = self.run_probe()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no cargo timing HTML found", result.stderr)

    def test_empty_directory_reports_no_timing(self):
        (self.root / "target/cargo-timings").mkdir(parents=True)
        result = self.run_probe()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no cargo timing HTML found", result.stderr)


if __name__ == "__main__":
    unittest.main()
