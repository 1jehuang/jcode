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
                    ), mock.patch.object(
                        self.gate,
                        "tracked_cargo_manifests",
                        lambda _: [
                            root / name
                            for name in tracked
                            if name == "Cargo.toml" or name.endswith("/Cargo.toml")
                        ],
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

    def test_same_named_file_outside_the_inline_module_does_not_hide_a_missing_one(self):
        code, output = self.scan(
            {
                "src/exec_worker.rs": "mod tests {\n    mod rotation;\n}\n",
                "src/exec_worker/rotation.rs": "",
            },
            ["src/exec_worker.rs", "src/exec_worker/rotation.rs"],
        )
        self.assertEqual(code, 1)
        self.assertIn("mod rotation; has no file", output)

    def test_char_literal_and_block_comment_braces_do_not_drop_the_scope(self):
        code, output = self.scan(
            {
                "src/exec_worker.rs": (
                    "mod tests {\n"
                    "    const CLOSE: char = '}';\n"
                    "    const OPEN: char = '{';\n"
                    "    /* } */\n"
                    "    mod rotation;\n"
                    "}\n"
                ),
                "src/exec_worker/tests/rotation.rs": "",
            },
            ["src/exec_worker.rs", "src/exec_worker/tests/rotation.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_lifetimes_and_raw_strings_do_not_disturb_scope_tracking(self):
        code, output = self.scan(
            {
                "src/exec_worker.rs": (
                    "mod tests {\n"
                    '    const RAW: &str = r#"}"#;\n'
                    "    fn borrow<'a>(value: &'a str) -> &'a str { value }\n"
                    "    mod rotation;\n"
                    "}\n"
                ),
                "src/exec_worker/tests/rotation.rs": "",
            },
            ["src/exec_worker.rs", "src/exec_worker/tests/rotation.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_byte_strings_follow_escape_rules_not_raw_string_rules(self):
        code, output = self.scan(
            {
                "src/exec_worker.rs": (
                    "mod tests {\n"
                    '    const BYTES: &[u8] = b"\\"}";\n'
                    "    const BYTE: u8 = b'}' ;\n"
                    "    mod rotation;\n"
                    "}\n"
                ),
                "src/exec_worker/tests/rotation.rs": "",
            },
            ["src/exec_worker.rs", "src/exec_worker/tests/rotation.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_same_line_attribute_and_mod_opens_a_scope(self):
        code, output = self.scan(
            {
                "src/exec_worker.rs": "#[cfg(test)] mod tests {\n    mod rotation;\n}\n",
                "src/exec_worker/tests/rotation.rs": "",
            },
            ["src/exec_worker.rs", "src/exec_worker/tests/rotation.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_brace_on_the_following_line_opens_a_scope(self):
        code, output = self.scan(
            {
                "src/exec_worker.rs": "mod tests\n{\n    mod rotation;\n}\n",
                "src/exec_worker/tests/rotation.rs": "",
            },
            ["src/exec_worker.rs", "src/exec_worker/tests/rotation.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_mod_inside_a_multiline_block_comment_is_not_a_declaration(self):
        code, output = self.scan(
            {
                "src/lib.rs": "/*\nmod unchecked;\n*/\nmod real;\n",
                "src/real.rs": "",
            },
            ["src/lib.rs", "src/real.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_mod_inside_a_multiline_string_is_not_a_declaration(self):
        code, output = self.scan(
            {
                "src/lib.rs": 'const TEXT: &str = "\nmod fake;\n";\nmod real;\n',
                "src/real.rs": "",
            },
            ["src/lib.rs", "src/real.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_mod_after_a_closed_impl_block_on_the_same_line_opens_a_scope(self):
        code, output = self.scan(
            {
                "src/exec_worker.rs": "impl F { fn x() {} } mod tests {\n    mod rotation;\n}\n",
                "src/exec_worker/tests/rotation.rs": "",
            },
            ["src/exec_worker.rs", "src/exec_worker/tests/rotation.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_a_closed_sibling_mod_does_not_stay_in_the_scope(self):
        code, output = self.scan(
            {
                "src/exec_worker.rs": "mod empty {} mod tests {\n    mod rotation;\n}\n",
                "src/exec_worker/tests/rotation.rs": "",
            },
            ["src/exec_worker.rs", "src/exec_worker/tests/rotation.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_a_path_attribute_with_whitespace_still_overrides_the_module(self):
        code, output = self.scan(
            {
                "src/lib.rs": '# [path = "custom.rs"]\nmod child;\n',
                "src/custom.rs": "",
            },
            ["src/lib.rs", "src/custom.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_declaration_before_a_same_line_opener_resolves_outside_it(self):
        # `mod child;` sits before `mod tests {` opens, so it resolves beside
        # lib.rs; only the following declaration lives inside `tests`.
        code, output = self.scan(
            {
                "src/lib.rs": "mod child; mod tests {\n    mod inside;\n}\n",
                "src/child.rs": "",
                "src/tests/inside.rs": "",
            },
            ["src/lib.rs", "src/child.rs", "src/tests/inside.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_declaration_before_a_same_line_opener_still_reports_a_missing_file(self):
        code, output = self.scan(
            {
                "src/lib.rs": "mod child; mod tests {\n    mod inside;\n}\n",
                "src/tests/inside.rs": "",
            },
            ["src/lib.rs", "src/tests/inside.rs"],
        )
        self.assertEqual(code, 1)
        self.assertIn("mod child; has no file", output)
        self.assertNotIn("mod inside;", output)

    def test_inline_path_attribute_dot_keeps_children_beside_the_file(self):
        # rustc resolves `mod child;` inside `#[path = "."] mod tests { }` in
        # lib.rs to src/child.rs, not src/tests/child.rs.
        code, output = self.scan(
            {
                "src/lib.rs": '#[path = "."]\nmod tests {\n    mod child;\n}\n',
                "src/child.rs": "",
            },
            ["src/lib.rs", "src/child.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_inline_path_attribute_directory_holds_the_children(self):
        code, output = self.scan(
            {
                "src/lib.rs": '#[path = "sub"]\nmod tests {\n    mod child;\n}\n',
                "src/sub/child.rs": "",
            },
            ["src/lib.rs", "src/sub/child.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_inline_path_attribute_in_a_non_root_file_ignores_the_stem_directory(self):
        # foo.rs with `#[path = "sub"] mod tests { }` resolves children in
        # src/sub, not src/foo/sub.
        code, output = self.scan(
            {
                "src/lib.rs": "mod foo;\n",
                "src/foo.rs": '#[path = "sub"]\nmod tests {\n    mod child;\n}\n',
                "src/sub/child.rs": "",
            },
            ["src/lib.rs", "src/foo.rs", "src/sub/child.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_inline_path_attribute_in_a_non_root_file_still_reports_a_missing_file(self):
        code, output = self.scan(
            {
                "src/lib.rs": "mod foo;\n",
                "src/foo.rs": '#[path = "sub"]\nmod tests {\n    mod child;\n}\n',
                "src/foo/sub/child.rs": "",
            },
            ["src/lib.rs", "src/foo.rs", "src/foo/sub/child.rs"],
        )
        self.assertEqual(code, 1)
        self.assertIn("mod child; has no file", output)

    def test_nested_inline_path_attribute_resolves_relative_to_the_enclosing_scope(self):
        code, output = self.scan(
            {
                "src/lib.rs": (
                    '#[path = "."]\nmod tests {\n    #[path = "sub"]\n    mod inner {\n'
                    "        mod child;\n    }\n}\n"
                ),
                "src/sub/child.rs": "",
            },
            ["src/lib.rs", "src/sub/child.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_inline_path_attribute_does_not_leak_to_a_closed_sibling(self):
        # `#[path = "sub"]` describes `empty` only; the sibling `tests` block
        # that opens later on the same line still resolves its children under
        # `tests/`.
        code, output = self.scan(
            {
                "src/lib.rs": '#[path = "sub"]\nmod empty {} mod tests {\n    mod child;\n}\n',
                "src/tests/child.rs": "",
            },
            ["src/lib.rs", "src/tests/child.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_each_inline_path_attribute_binds_to_its_own_module_on_one_line(self):
        # rustc gives each block the attribute written in front of it, so both
        # `empty` and `tests` resolve their children under `sub/`.
        code, output = self.scan(
            {
                "src/lib.rs": (
                    '#[path = "sub"]\nmod empty {} #[path = "sub"] mod tests {\n'
                    "    mod child;\n}\n"
                ),
                "src/sub/child.rs": "",
            },
            ["src/lib.rs", "src/sub/child.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_stacked_attributes_keep_the_path_override(self):
        # `#[cfg(test)]` between the path attribute and its module must not
        # clear the pending path: rustc still resolves children under sub/.
        code, output = self.scan(
            {
                "src/lib.rs": '#[path = "sub"]\n#[cfg(test)]\nmod tests {\n    mod child;\n}\n',
                "src/sub/child.rs": "",
            },
            ["src/lib.rs", "src/sub/child.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_inline_path_attribute_still_reports_a_missing_file(self):
        code, output = self.scan(
            {
                "src/lib.rs": '#[path = "."]\nmod tests {\n    mod child;\n}\n',
                "src/tests/child.rs": "",
            },
            ["src/lib.rs", "src/tests/child.rs"],
        )
        self.assertEqual(code, 1)
        self.assertIn("mod child; has no file", output)

    def test_binary_root_resolves_children_beside_itself(self):
        # A binary under src/bin/ is a crate root, so rustc looks for
        # src/checks/child.rs, not src/test_api/checks/child.rs.
        code, output = self.scan(
            {
                "Cargo.toml": "[package]\nname = \"probe\"\n",
                "src/bin/test_api.rs": "mod checks {\n    mod child;\n}\n",
                "src/bin/checks/child.rs": "",
            },
            ["Cargo.toml", "src/bin/test_api.rs", "src/bin/checks/child.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_binary_root_still_reports_a_missing_child(self):
        code, output = self.scan(
            {
                "Cargo.toml": "[package]\nname = \"probe\"\n",
                "src/bin/test_api.rs": "mod checks {\n    mod child;\n}\n",
                "src/bin/test_api/checks/child.rs": "",
            },
            ["Cargo.toml", "src/bin/test_api.rs", "src/bin/test_api/checks/child.rs"],
        )
        self.assertEqual(code, 1)
        self.assertIn("mod child; has no file", output)

    def test_a_nested_bin_directory_is_an_ordinary_module_directory(self):
        # src/tools/bin/helper.rs is a plain module, so its children live in
        # helper/; only Cargo's src/bin holds crate roots.
        code, output = self.scan(
            {
                "Cargo.toml": "[package]\nname = \"probe\"\n",
                "src/tools/bin/helper.rs": "mod checks {\n    mod child;\n}\n",
                "src/tools/bin/helper/checks/child.rs": "",
            },
            [
                "Cargo.toml",
                "src/tools/bin/helper.rs",
                "src/tools/bin/helper/checks/child.rs",
            ],
        )
        self.assertEqual(code, 0, output)

    def test_a_nested_bin_directory_still_reports_a_missing_child(self):
        code, output = self.scan(
            {
                "Cargo.toml": "[package]\nname = \"probe\"\n",
                "src/tools/bin/helper.rs": "mod checks {\n    mod child;\n}\n",
                "src/tools/bin/checks/child.rs": "",
            },
            ["Cargo.toml", "src/tools/bin/helper.rs", "src/tools/bin/checks/child.rs"],
        )
        self.assertEqual(code, 1)
        self.assertIn("mod child; has no file", output)

    def test_integration_test_root_resolves_children_beside_itself(self):
        code, output = self.scan(
            {
                "Cargo.toml": "[package]\nname = \"probe\"\n",
                "tests/root.rs": "mod checks {\n    mod child;\n}\n",
                "tests/checks/child.rs": "",
            },
            ["tests/root.rs", "tests/checks/child.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_nested_tests_directory_is_not_a_crate_root(self):
        # src/exec_worker/tests/rotation.rs is a module file, not a target root,
        # so its children belong in rotation/.
        code, output = self.scan(
            {
                "src/exec_worker/tests/rotation.rs": "mod detail;\n",
                "src/exec_worker/tests/rotation/detail.rs": "",
            },
            ["src/exec_worker/tests/rotation.rs", "src/exec_worker/tests/rotation/detail.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_manifest_declared_target_is_treated_as_a_crate_root(self):
        # `[[bin]] path = "tools/cli.rs"` makes tools/cli.rs a crate root even
        # though it is not under src/bin/.
        code, output = self.scan(
            {
                "Cargo.toml": '[package]\nname = "probe"\n\n[[bin]]\nname = "cli"\npath = "tools/cli.rs"\n',
                "tools/cli.rs": "mod checks {\n    mod child;\n}\n",
                "tools/checks/child.rs": "",
            },
            ["Cargo.toml", "tools/cli.rs", "tools/checks/child.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_manifest_path_outside_a_target_section_is_not_a_root(self):
        code, output = self.scan(
            {
                "Cargo.toml": '[package]\nname = "probe"\nversion = "0.1.0"\n\n[dependencies]\npath = "tools/cli.rs"\n',
                "tools/cli.rs": "mod checks {\n    mod child;\n}\n",
                "tools/cli/checks/child.rs": "",
            },
            ["Cargo.toml", "tools/cli.rs", "tools/cli/checks/child.rs"],
        )
        self.assertEqual(code, 0, output)

    def test_manifest_declared_root_still_reports_a_missing_child(self):
        code, output = self.scan(
            {
                "Cargo.toml": '[package]\nname = "probe"\n\n[[bin]]\nname = "cli"\npath = "tools/cli.rs"\n',
                "tools/cli.rs": "mod checks {\n    mod child;\n}\n",
                "tools/cli/checks/child.rs": "",
            },
            ["Cargo.toml", "tools/cli.rs", "tools/cli/checks/child.rs"],
        )
        self.assertEqual(code, 1)
        self.assertIn("mod child; has no file", output)


if __name__ == "__main__":
    unittest.main()
