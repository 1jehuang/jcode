# Purpose: Integration tests for the release-note JSON renderer.
"""Integration coverage for the release-note JSON renderer."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]


class ReleaseNotesTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.repo = Path(self.temp.name)
        subprocess.run(["git", "init", "--quiet", str(self.repo)], check=True)
        (self.repo / "scripts").mkdir()
        (self.repo / "changelog").mkdir()
        shutil.copy2(
            ROOT / "scripts/generate_release_notes.sh",
            self.repo / "scripts/generate_release_notes.sh",
        )

    def render(self, entry):
        (self.repo / "changelog/v9.9.9.json").write_text(
            json.dumps(entry), encoding="utf-8"
        )
        env = os.environ.copy()
        env.update(GITHUB_REPOSITORY="example/jcode", JCODE_SKIP_GITHUB_API="1")
        return subprocess.run(
            ["bash", "scripts/generate_release_notes.sh", "v9.9.9", "v9.9.8"],
            cwd=self.repo,
            env=env,
            check=True,
            capture_output=True,
            text=True,
        ).stdout

    def test_visual_ui_renders_between_highlights_and_improvements(self):
        output = self.render({
            "title": "Clearer interface",
            "highlights": ["A major change"],
            "visual_ui": ["Clearer status indicators", "Sharper Unicode: → ✓"],
            "improvements": ["Faster startup"],
            "fixes": ["Fixed reconnects"],
        })
        self.assertEqual(output, """**Clearer interface**

### Highlights

- A major change

### Visual & UI

- Clearer status indicators
- Sharper Unicode: → ✓

### Improvements

- Faster startup

### Fixes

- Fixed reconnects

**Full changelog**: https://github.com/example/jcode/compare/v9.9.8...v9.9.9
""")

    def test_legacy_entry_is_unchanged(self):
        self.assertEqual(self.render({
            "highlights": ["A major change"],
            "improvements": ["Faster startup"],
            "fixes": ["Fixed reconnects"],
        }), """### Highlights

- A major change

### Improvements

- Faster startup

### Fixes

- Fixed reconnects

**Full changelog**: https://github.com/example/jcode/compare/v9.9.8...v9.9.9
""")

    def test_empty_or_null_visual_ui_omits_heading(self):
        for value in ([], None):
            with self.subTest(value=value):
                output = self.render({"visual_ui": value, "fixes": ["Fixed reconnects"]})
                self.assertNotIn("Visual & UI", output)
                self.assertIn("### Fixes\n\n- Fixed reconnects", output)

    def test_visual_ui_can_be_the_only_section(self):
        self.assertEqual(self.render({"visual_ui": ["Clearer status indicators"]}), """### Visual & UI

- Clearer status indicators

**Full changelog**: https://github.com/example/jcode/compare/v9.9.8...v9.9.9
""")


if __name__ == "__main__":
    unittest.main()
