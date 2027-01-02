#!/usr/bin/env python3
"""Offline test for the per-run lines of profile_spawn.py. No server or client is started."""

import contextlib
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import profile_spawn


class NeverReady(unittest.TestCase):
    def test_run_without_a_ready_time_is_printed_and_saved(self):
        server = {"ready_ms": None}
        client = {"client": {}, "server": None, "server_ready_ms": None, "startup_profile": None}
        out = io.StringIO()
        with tempfile.TemporaryDirectory() as temp, \
             patch.object(profile_spawn, "_HAVE_PTY", True), \
             patch.object(profile_spawn, "profile_server_spawn", return_value=server), \
             patch.object(profile_spawn, "profile_client_spawn", return_value=client), \
             patch.object(profile_spawn.subprocess, "run"), \
             contextlib.redirect_stdout(out):
            saved = Path(temp) / "out.json"
            argv = ["profile_spawn.py", sys.executable, "--runs", "2", "--json", str(saved)]
            with patch.object(sys, "argv", argv):
                self.assertEqual(profile_spawn.main(), 0)
            results = json.loads(saved.read_text())
        self.assertEqual(out.getvalue().count(": ready=0.0ms"), 2)
        self.assertEqual(out.getvalue().count("server_ready=0.0ms"), 2)
        self.assertEqual(results["server"], [server] * 2)
        self.assertEqual(results["client_full"], [client] * 2)


if __name__ == "__main__":
    unittest.main()
