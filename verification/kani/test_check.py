"""Contract tests ensure verifier failures cannot masquerade as counterexamples."""
import importlib.util
from pathlib import Path
import unittest


SPEC = importlib.util.spec_from_file_location("kani_check", Path(__file__).with_name("check.py"))
CHECK = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECK)


class CounterexampleContractTests(unittest.TestCase):
    def test_accepts_only_the_expected_failed_property(self):
        output = """Check 1: main.assertion.1
 - Status: FAILURE
 - Description: mismatched local account must block
VERIFICATION:- FAILED
"""
        self.assertTrue(CHECK.expected_counterexample(output, "mismatched local account must block"))
        self.assertFalse(CHECK.expected_counterexample(output, "replacement mode is explicit"))

    def test_compile_failure_is_not_a_counterexample(self):
        self.assertFalse(CHECK.expected_counterexample(
            "error: compile failed: mismatched local account must block", "mismatched local account must block"))

    def test_unwinding_failure_is_not_the_required_property_failure(self):
        output = """Check 1: loop.unwind.1
 - Status: FAILURE
 - Description: unwinding assertion loop 1
Check 2: main.assertion.1
 - Status: SUCCESS
 - Description: mismatched local account must block
VERIFICATION:- FAILED
"""
        self.assertFalse(CHECK.expected_counterexample(output, "mismatched local account must block"))

    def test_passing_verification_is_not_a_counterexample(self):
        output = """Check 1: main.assertion.1
 - Status: SUCCESS
 - Description: mismatched local account must block
VERIFICATION:- SUCCESSFUL
"""
        self.assertFalse(CHECK.expected_counterexample(output, "mismatched local account must block"))

    def test_expected_property_plus_unwinding_failure_is_rejected(self):
        output = """Check 1: loop.unwind.1
 - Status: FAILURE
 - Description: unwinding assertion loop 1
Check 2: main.assertion.1
 - Status: FAILURE
 - Description: mismatched local account must block
VERIFICATION:- FAILED
"""
        self.assertFalse(CHECK.expected_counterexample(output, "mismatched local account must block"))

    def test_expected_failure_requires_verification_failure_marker(self):
        self.assertFalse(CHECK.expected_counterexample(
            "Check 1: assertion.1\n - Status: FAILURE\n - Description: expected", "expected"))


if __name__ == "__main__":
    unittest.main()
