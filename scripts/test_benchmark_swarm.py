#!/usr/bin/env python3
"""Offline tests for benchmark_swarm.py. No server or agent is started."""

import contextlib
import io
import tempfile
import time
import unittest
from unittest.mock import patch

import benchmark_swarm


class MissingCycleCount(unittest.TestCase):
    def test_missing_cycle_count_is_not_the_baseline(self):
        with tempfile.TemporaryDirectory() as workspace, contextlib.redirect_stdout(io.StringIO()):
            self.assertIsNone(benchmark_swarm.get_cycles(workspace))

    def test_trial_without_a_cycle_count_is_an_error(self):
        with patch.object(benchmark_swarm, "get_cycles", return_value=None), \
             patch.object(benchmark_swarm, "send_cmd", return_value=(True, '{"status": "completed"}', "")), \
             contextlib.redirect_stdout(io.StringIO()), self.assertRaises(RuntimeError):
            benchmark_swarm.poll_job("job", "session", "/none", time.time(), 5, 0, "single")

    def test_failed_trial_cannot_win(self):
        # A measured trial never ends above the baseline, so the real case is a tie.
        results = {"single": {"cycles": benchmark_swarm.BASELINE, "time_seconds": 1, "error": "broken"},
                   "swarm": {"cycles": benchmark_swarm.BASELINE, "time_seconds": 1}}
        with contextlib.redirect_stdout(io.StringIO()) as out:
            benchmark_swarm.print_comparison(results)
        self.assertNotIn("Winner", out.getvalue())
        self.assertIn("ERROR", out.getvalue())


if __name__ == "__main__":
    unittest.main()
