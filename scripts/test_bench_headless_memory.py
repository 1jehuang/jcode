#!/usr/bin/env python3
"""Offline tests for bench_headless_memory.py. No tool, model or login is used."""

import os
from pathlib import Path
import sys
import tempfile
import time
import unittest

import bench_headless_memory


class SilentTool(unittest.TestCase):
    def stop_later(self, proc):
        self.addCleanup(proc.stdout.close)
        self.addCleanup(proc.wait)
        self.addCleanup(proc.stdin.close)
        self.addCleanup(proc.kill)

    def test_read_until_keeps_buffered_lines_and_times_out_on_silence(self):
        code = r"import time; print('{\"n\": 1}\n{\"n\": 2}', flush=True); time.sleep(60)"
        proc = bench_headless_memory.JsonLineProc(
            [sys.executable, "-c", code], os.getcwd(), os.environ.copy())
        self.stop_later(proc.proc)
        for wanted in (1, 2):
            self.assertIsNone(proc.read_until(lambda ev: "" if ev["n"] == wanted else None, 10))
        started = time.monotonic()
        self.assertEqual(proc.read_until(lambda ev: None, 0.2), "timeout")
        self.assertLess(time.monotonic() - started, 5)

    def test_claude_turn_times_out_on_silence(self):
        with tempfile.TemporaryDirectory() as temp:
            claude = Path(temp) / "claude"
            claude.write_text("#!/bin/sh\nread -r _\n"
                              "echo '{\"type\": \"result\", \"result\": \"one\"}'\nexec sleep 60\n")
            claude.chmod(0o755)
            session = bench_headless_memory.ClaudeSession(str(claude), temp, "")
            self.stop_later(session.proc)
            self.assertIsNone(session.turn("first", 10))
            self.assertEqual(session.last_result, "one")
            started = time.monotonic()
            self.assertEqual(session.turn("second", 0.2), "timeout")
            self.assertLess(time.monotonic() - started, 5)


if __name__ == "__main__":
    unittest.main()
