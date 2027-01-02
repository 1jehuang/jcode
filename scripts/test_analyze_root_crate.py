#!/usr/bin/env python3
"""Regression tests for #[cfg(test)] filtering in analyze_root_crate."""
import importlib.util
from pathlib import Path
import tempfile
import unittest


def load_analyze():
    spec = importlib.util.spec_from_file_location(
        "analyze_root_crate",
        Path(__file__).with_name("analyze_root_crate.py"),
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class OutboundRefsCfgTestTests(unittest.TestCase):
    def refs_for(self, source: str) -> set[str]:
        module = load_analyze()
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "sample.rs"
            path.write_text(source, encoding="utf-8")
            refs, _ = module.outbound_refs([str(path)], "self_mod", exclude_tests=True)
            return refs

    def test_semicolon_cfg_test_does_not_leak_into_next_production_block(self):
        source = "\n".join([
            "#[cfg(test)]",
            "mod tests;",
            "fn prod() { crate::secret::call(); }",
        ])
        self.assertEqual(self.refs_for(source), {"secret"})

    def test_cfg_test_use_with_extra_attr_does_not_leak(self):
        source = "\n".join([
            "#[cfg(test)]",
            '#[path = "sample_tests.rs"]',
            "mod tests;",
            "#[cfg(test)]",
            "use crate::only_test::helper;",
            "pub struct Item { field: crate::real::Type }",
        ])
        self.assertEqual(self.refs_for(source), {"real"})

    def test_single_line_cfg_test_items_are_skipped_without_leaking(self):
        source = "\n".join([
            "#[cfg(test)] use crate::only_test::a;",
            "#[cfg(test)] mod tests { use crate::only_test::b; }",
            "fn prod() { crate::secret::call(); }",
        ])
        self.assertEqual(self.refs_for(source), {"secret"})

    def test_multiline_cfg_test_blocks_and_imports_remain_excluded(self):
        source = "\n".join([
            "#[cfg(test)]",
            "use crate::only_test::{",
            "    alpha,",
            "    beta,",
            "};",
            "#[cfg(test)]",
            "mod tests {",
            "    fn t() { crate::only_test::call(); }",
            "}",
            "fn prod() { crate::real::call(); }",
        ])
        self.assertEqual(self.refs_for(source), {"real"})

    def test_array_semicolon_in_split_cfg_test_signature_stays_excluded(self):
        source = "\n".join([
            "#[cfg(test)]",
            "fn helper(data: [u8; 4],",
            "    count: usize) {",
            "    crate::only_test::call();",
            "}",
            "fn prod() { crate::real::call(); }",
        ])
        self.assertEqual(self.refs_for(source), {"real"})

    def test_multiline_cfg_test_strings_do_not_leak_into_next_item(self):
        for declaration in (
            'const MESSAGE: &str = "hello\nworld";',
            'const MESSAGE: &str = r#"hello\nworld"#;',
        ):
            with self.subTest(declaration=declaration):
                source = "\n".join([
                    "#[cfg(test)]",
                    declaration,
                    "fn prod() { crate::real::call(); }",
                ])
                self.assertEqual(self.refs_for(source), {"real"})

    def test_trailing_comments_after_semicolon_cfg_test_item_do_not_leak(self):
        cases = [
            "#[cfg(test)]\nmod tests; // don't include this\nfn prod() { crate::real::call(); }",
            "#[cfg(test)]\nmod tests; /* test helpers */\nfn prod() { crate::real::call(); }",
            '#[cfg(test)]\nconst URL: &str = "https://a.example"; // don\'t leak\nfn prod() { crate::real::call(); }',
        ]
        for source in cases:
            with self.subTest(source=source):
                self.assertEqual(self.refs_for(source), {"real"})


if __name__ == "__main__":
    unittest.main()
