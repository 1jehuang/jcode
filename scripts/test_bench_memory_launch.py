#!/usr/bin/env python3
"""Offline test for the session launcher in bench_memory_cli.py."""

import os
from pathlib import Path
import sys
import unittest

import bench_memory_cli


class LaunchInteractive(unittest.TestCase):
    def test_tool_that_exits_at_once_is_reported_not_ready(self):
        launch = bench_memory_cli.launch_interactive(
            [sys.executable, "-c", ""], Path.cwd(), os.environ.copy(), 10, 0)
        os.close(launch.master_fd)
        self.assertFalse(launch.ready)
        self.assertEqual(launch.pgid, launch.root_pid)


if __name__ == "__main__":
    unittest.main()
