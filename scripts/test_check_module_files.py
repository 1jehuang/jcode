#!/usr/bin/env python3
"""Regression tests for the `mod x;` file-resolution gate."""
import contextlib
import importlib.util
import io
from pathlib import Path
import tempfile
import unittest
from unittest import mock


def load(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class InlineModuleScopeTests(unittest.TestCase):
    def setUp(self):
        self.gate = load("check_module_files")

    def scan(self, files, tracked):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name, text in files.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)
            out = io.StringIO()
            with mock.patch.object(self.gate, "repo_root_from_git", lambda: root), \
                    mock.patch.object(
                        self.gate, "tracked_rust_files", lambda _: [root / name for name in tracked]
                    ), contextlib.redirect_stdout(out):
                code = self.gate.main()
            return code, out.getvalue()

    def test_inline_mod_resolves_into_its_own_directory(self):
        code, output = self.scan(
            {
                "src/exec_worker.rs": "mod tests {\n    mod rotation;\n}\n",
                "src/exec_worker/tests/rotation.rs": "",
            },
            ["src/exec_worker.rs", "src/exec_worker/tests/rotation.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_missing_nested_mod_still_fails(self):
        code, output = self.scan(
            {
                "src/exec_worker.rs": "mod tests {\n    mod present;\n    mod absent;\n}\n",
                "src/exec_worker/tests/present.rs": "",
            },
            ["src/exec_worker.rs", "src/exec_worker/tests/present.rs"],
        )
        self.assertEqual(code, 1)
        self.assertIn("mod absent; has no file", output)
        self.assertNotIn("mod present;", output)

    def test_file_scope_mod_still_matches_beside_its_file(self):
        code, output = self.scan(
            {
                "src/lib.rs": "mod sibling;\n",
                "src/sibling.rs": "",
            },
            ["src/lib.rs", "src/sibling.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_braces_inside_strings_and_comments_do_not_open_scopes(self):
        code, output = self.scan(
            {
                "src/exec_worker.rs": (
                    "mod tests {\n"
                    '    const TEXT: &str = "mod fake {";\n'
                    "    // mod commented {\n"
                    "    mod real;\n"
                    "}\n"
                ),
                "src/exec_worker/tests/real.rs": "",
            },
            ["src/exec_worker.rs", "src/exec_worker/tests/real.rs"],
        )
        self.assertEqual(code, 0, output)


if __name__ == "__main__":
    unittest.main()
