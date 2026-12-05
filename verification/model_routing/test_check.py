#!/usr/bin/env python3
"""Fast extraction regressions, independent of Rust/Kani availability."""
import unittest

import check


class ExtractionTests(unittest.TestCase):
    def test_function_preserves_body_and_stops_at_top_level_close(self):
        source = 'pub fn example(x: bool) {\n    if x { println!("{{}}"); }\n}\nfn next() {\n}\n'
        self.assertEqual(check.function(source, 'example'), source.split('fn next')[0])

    def test_missing_function_fails_closed(self):
        with self.assertRaises(ValueError):
            check.function('fn unrelated() {\n}\n', 'missing')

    def test_production_ranking_and_parser_are_verbatim(self):
        source = check.assemble()
        policy = check.POLICY.read_text()
        for name in ('ranked_flagship_for_provider', 'parse_frontier_version_for_family',
                     'newest_frontier_release', 'version_cmp'):
            self.assertIn(check.function(policy, name).rstrip(), source)
        helper = check.ROOT / 'crates/jcode-base/src/auth/model_routing_policy.rs'
        if helper.exists():
            self.assertIn(helper.read_text(), source)

    def test_negative_control_changes_only_the_parser(self):
        source = check.assemble()
        legacy = check.assemble(legacy=True)
        production_parser = check.function(source, 'parse_frontier_version_for_family').rstrip()
        legacy_parser = check.function(legacy, 'parse_frontier_version_for_family').rstrip()
        self.assertNotEqual(production_parser, legacy_parser)
        self.assertEqual(source.replace(production_parser, legacy_parser, 1), legacy)


if __name__ == '__main__':
    unittest.main()
