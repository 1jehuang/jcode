#!/usr/bin/env python3
"""Offline tests for which processes bench_memory_cli.py kills. Nothing real is started or killed."""

import contextlib
import io
import os
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

import bench_memory_cli
from bench_memory_cli import SessionLaunch, ToolSpec


class Cleanup(unittest.TestCase):
    SPEC = ToolSpec("fake", [sys.executable, "-c", ""], [sys.executable, "--version"],
                    extra_proc_patterns=("fake-daemon",))

    def test_running_tool_is_refused_and_never_killed(self):
        with patch.object(bench_memory_cli, "build_specs", return_value={"fake": self.SPEC}), \
             patch.object(bench_memory_cli, "collect_pattern_pids", return_value={4242}), \
             patch.object(sys, "argv", ["bench", "--sessions", "1", "--tools", "fake"]), \
             patch.object(os, "kill") as kill, contextlib.redirect_stderr(io.StringIO()) as err, \
             self.assertRaises(SystemExit):
            bench_memory_cli.main()
        self.assertIn("already running (pid 4242)", err.getvalue())
        kill.assert_not_called()

    def test_cleanup_kills_only_processes_of_this_run(self):
        launch = SessionLaunch(1, 1, os.open(os.devnull, os.O_RDONLY), False, False, None, None, None, None)
        with patch.object(bench_memory_cli, "launch_interactive", return_value=launch), \
             patch.object(bench_memory_cli, "collect_pattern_pids", return_value={4242, 4343}), \
             patch.object(bench_memory_cli, "has_env_entry", side_effect=lambda pid, _: pid == 4343), \
             patch.object(bench_memory_cli, "sum_tree_pss", return_value=(1.0, 1)), \
             patch.object(bench_memory_cli, "sum_tree_rss", return_value=1.0), \
             patch.object(bench_memory_cli, "terminate_pgroup"), patch.object(os, "kill") as kill:
            bench_memory_cli.run_tool(self.SPEC, 1, Path.cwd(), 5, 0)
        self.assertEqual([call.args[0] for call in kill.call_args_list], [4343])


if __name__ == "__main__":
    unittest.main()
