#!/usr/bin/env python3
"""Offline test for the session bookkeeping in test_swarm.py. No server is contacted."""

import unittest
from unittest.mock import patch

import test_swarm


class LeftoverSessions(unittest.TestCase):
    def test_leftover_sessions_are_destroyed(self):
        sent = []

        def send(cmd, *_):
            sent.append(cmd)
            return True, '{"session_id": "s%d"}' % len(sent), ""

        with patch.object(test_swarm, "send_cmd", side_effect=send):
            first = test_swarm.create_session()
            second = test_swarm.create_session()
            test_swarm.destroy_session(first)
            test_swarm.destroy_leftover_sessions()
        self.assertEqual(sent[2:], [f"destroy_session:{first}", f"destroy_session:{second}"])


if __name__ == "__main__":
    unittest.main()
