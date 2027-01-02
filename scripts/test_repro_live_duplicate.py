#!/usr/bin/env python3
"""Offline tests for repro_live_duplicate.py. No server or client is started."""

import unittest

import repro_live_duplicate
from repro_live_duplicate import StageResult


class UncheckedStages(unittest.TestCase):
    def test_stage_without_a_reading_is_not_clean(self):
        good = [StageResult(name, "c", 1, {}) for name in (
            "fresh-resume", "second-attach/after-B-attach", "post-reload", "detach-reattach/reattach")]
        unchecked = repro_live_duplicate.unchecked_stages
        self.assertEqual(unchecked(good), [])
        self.assertEqual(unchecked([]), list(repro_live_duplicate.STAGES))
        good[2].error = "non-JSON history"
        self.assertEqual(unchecked(good), ["post-reload"])


if __name__ == "__main__":
    unittest.main()
