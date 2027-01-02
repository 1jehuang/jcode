#!/usr/bin/env python3
"""Offline test for profile_spawn.py. No jcode binary is started."""

import signal
import subprocess
import unittest
from unittest.mock import patch

import profile_spawn


class ClientSpawn(unittest.TestCase):
    def stop_server(self, **popen):
        """Profile a client next to a stand-in server; return the server's exit status."""
        server = subprocess.Popen(["sleep", "60"], **popen)
        self.addCleanup(server.wait)
        self.addCleanup(server.kill)

        def find(env, exclude):
            return server.pid if server.poll() is None else None

        with patch.object(profile_spawn, "find_child_server", side_effect=find):
            profile_spawn.profile_client_spawn("/bin/cat", 0.01, 0.1)
        return server.wait(timeout=5)

    def test_detached_server_is_stopped_with_the_client(self):
        self.assertEqual(self.stop_server(), -signal.SIGTERM)

    def test_server_that_ignores_sigterm_is_killed(self):
        # An ignored signal stays ignored across exec, so this sleep survives SIGTERM.
        status = self.stop_server(preexec_fn=lambda: signal.signal(signal.SIGTERM, signal.SIG_IGN))
        self.assertEqual(status, -signal.SIGKILL)


if __name__ == "__main__":
    unittest.main()
