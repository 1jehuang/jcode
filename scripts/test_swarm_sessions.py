#!/usr/bin/env python3
"""Offline tests for the session bookkeeping in test_swarm.py. No server is contacted."""

import contextlib
import io
import os
import unittest
from unittest.mock import patch

import test_swarm


class LeftoverSessions(unittest.TestCase):
    def setUp(self):
        self.sent = []
        self.broken = set()
        self.addCleanup(test_swarm.OPEN_SESSIONS.clear)
        patcher = patch.object(test_swarm, "send_cmd", side_effect=self.send)
        patcher.start()
        self.addCleanup(patcher.stop)

    def send(self, cmd, *_):
        self.sent.append(cmd)
        if cmd in self.broken:
            raise OSError("server went away")
        return True, '{"session_id": "s%d"}' % len(self.sent), ""

    def test_leftover_sessions_are_destroyed(self):
        first = test_swarm.create_session()
        second = test_swarm.create_session()
        test_swarm.destroy_session(first)
        test_swarm.destroy_leftover_sessions()
        self.assertEqual(self.sent[2:], [f"destroy_session:{first}", f"destroy_session:{second}"])

    def test_cleanup_goes_on_when_one_destroy_fails(self):
        first = test_swarm.create_session()
        second = test_swarm.create_session()
        self.broken = {f"destroy_session:{second}"}
        with contextlib.redirect_stdout(io.StringIO()):
            test_swarm.destroy_leftover_sessions()
        self.assertEqual(self.sent[2:], [f"destroy_session:{second}", f"destroy_session:{first}"])
        self.assertEqual(test_swarm.OPEN_SESSIONS, [])

    def test_main_destroys_the_sessions_of_a_test_that_raises(self):
        def leaky():
            test_swarm.create_session()
            raise RuntimeError("stopped early")

        fakes = {name: lambda: True for name in vars(test_swarm) if name.startswith("test_")}
        fakes["test_coordinator_election"] = leaky
        out = io.StringIO()
        with patch.multiple(test_swarm, DEBUG_SOCKET=os.devnull, **fakes), \
             contextlib.redirect_stdout(out), contextlib.redirect_stderr(out), \
             self.assertRaises(SystemExit) as stop:
            test_swarm.main()
        self.assertEqual(stop.exception.code, 1)
        self.assertEqual(self.sent, [f"create_session:{test_swarm.TEST_DIR}", "destroy_session:s1"])
        # The tests after the failed one still ran.
        self.assertIn(f"{len(fakes) - 1}/{len(fakes)} tests passed", out.getvalue())


if __name__ == "__main__":
    unittest.main()
