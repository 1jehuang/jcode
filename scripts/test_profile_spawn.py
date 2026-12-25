#!/usr/bin/env python3
"""Offline test for profile_spawn.py. No jcode binary is started."""

import subprocess
import unittest
from unittest.mock import patch

import profile_spawn


class ClientSpawn(unittest.TestCase):
    def test_detached_server_is_stopped_with_the_client(self):
        server = subprocess.Popen(["sleep", "60"])
        self.addCleanup(server.wait)
        self.addCleanup(server.kill)

        def find(env, exclude):
            return server.pid if server.poll() is None else None

        with patch.object(profile_spawn, "find_child_server", side_effect=find):
            profile_spawn.profile_client_spawn("/bin/cat", 0.01, 0.1)
        self.assertIsNotNone(server.poll())


if __name__ == "__main__":
    unittest.main()
