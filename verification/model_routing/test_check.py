#!/usr/bin/env python3
"""Fast extraction regressions, independent of Rust/Kani availability."""
import unittest
from pathlib import Path
import subprocess
from unittest.mock import patch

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

    def test_model_id_and_provider_lookup_dependencies_are_verbatim(self):
        source = check.assemble()
        core = check.ROOT / 'crates/jcode-provider-core/src'
        self.assertTrue((core / 'model_id.rs').read_text() in source,
                        'production model-id module must remain verbatim')
        models = (core / 'models.rs').read_text()
        for name in ('normalize_provider_id', 'provider_key_from_hint',
                     'provider_for_model_with_hint', 'provider_for_model'):
            self.assertTrue(check.function(models, name).rstrip() in source,
                            f'production dependency {name} must remain verbatim')

    def test_negative_control_changes_only_the_parser(self):
        source = check.assemble()
        legacy = check.assemble(legacy=True)
        production_parser = check.function(source, 'parse_frontier_version_for_family').rstrip()
        legacy_parser = check.function(legacy, 'parse_frontier_version_for_family').rstrip()
        self.assertNotEqual(production_parser, legacy_parser)
        self.assertEqual(source.replace(production_parser, legacy_parser, 1), legacy)


class FailureContractTests(unittest.TestCase):
    production = 'PASS: 156663 ordered catalog/tier checks against production ranking\n'
    legacy = ("thread 'exhaustive_production_policy' panicked at src/main.rs:1:1:\n"
              'NAMED_PROFILE_REGRESSION\ntest result: FAILED.\n')

    def validate(self, outcomes=None, production=None, legacy=None, kani=False):
        check.validate_results(
            outcomes if outcomes is not None else {'production': 0, 'legacy-parser': 1},
            self.production if production is None else production,
            self.legacy if legacy is None else legacy, kani=kani)

    def test_accepts_only_semantic_negative_controls_for_each_runner(self):
        for status in (1, 101):
            self.validate({'production': 0, 'legacy-parser': status})

    def test_production_failure_is_not_masked_by_counterexample(self):
        with self.assertRaises(SystemExit):
            self.validate({'production': 1, 'legacy-parser': 1})

    def test_surviving_mutant_and_infrastructure_exit_codes_fail(self):
        for status in (0, 2, 124, 127, 137, -9):
            with self.subTest(status=status), self.assertRaises(SystemExit):
                self.validate({'production': 0, 'legacy-parser': status})

    def test_missing_or_zero_exhaustive_checks_fail(self):
        for output in ('', 'PASS: 0 ordered catalog/tier checks'):
            with self.subTest(output=output), self.assertRaises(SystemExit):
                self.validate(production=output)

    def test_compile_failure_unrelated_panic_and_missing_evidence_fail(self):
        outputs = ['error: cannot find value NAMED_PROFILE_REGRESSION', 'panic: unrelated']
        outputs += [self.legacy.replace(marker, '') for marker in (
            'NAMED_PROFILE_REGRESSION', 'panicked at', 'exhaustive_production_policy',
            'test result: FAILED.')]
        for output in outputs:
            with self.subTest(output=output), self.assertRaises(SystemExit):
                self.validate(legacy=output)

    def test_kani_must_succeed_when_requested(self):
        for status in (1, 137, None):
            with self.subTest(status=status), self.assertRaises(SystemExit):
                self.validate({'production': 0, 'legacy-parser': 1, 'kani': status}, kani=True)
        self.validate({'production': 0, 'legacy-parser': 1, 'kani': 0}, kani=True)


class RunnerTests(unittest.TestCase):
    @patch.object(check.subprocess, 'run')
    def test_default_runner_uses_justrust(self, run):
        run.return_value = subprocess.CompletedProcess([], 0, 'hosted')
        result = check.run_native(Path('/example'), 'justrust')
        self.assertEqual(run.call_args.args[0][0], 'justrust')
        self.assertEqual(result.stdout, 'hosted')

    @patch.object(check.subprocess, 'run')
    def test_rustc_compile_failure_does_not_execute_stale_binary(self, run):
        run.return_value = subprocess.CompletedProcess([], 1, 'compile failure')
        result = check.run_native(Path('/example'), 'rustc')
        self.assertEqual(run.call_count, 1)
        self.assertEqual(run.call_args.args[0][0], 'rustc')
        self.assertEqual(result.returncode, 1)

    @patch.object(check.subprocess, 'run')
    def test_rustc_test_status_and_both_logs_are_preserved(self, run):
        run.side_effect = [subprocess.CompletedProcess([], 0, 'compile warning\n'),
                           subprocess.CompletedProcess([], 1, 'semantic failure\n')]
        result = check.run_native(Path('/example'), 'rustc')
        self.assertEqual(run.call_count, 2)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, 'compile warning\nsemantic failure\n')


if __name__ == '__main__':
    unittest.main()
