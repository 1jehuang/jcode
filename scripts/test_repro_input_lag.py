#!/usr/bin/env python3
"""Offline tests for repro_input_lag.py. No server or client is started."""

from pathlib import Path
import unittest
from unittest.mock import patch

import repro_input_lag


class CreateSession(unittest.TestCase):
    def test_session_id_from_json_or_bare_answer(self):
        for answer in ('{"session_id": "s1", "friendly_name": "fox"}', "s1\n", "created s1"):
            with patch.object(repro_input_lag, "dbg", return_value=answer):
                self.assertEqual(repro_input_lag.create_session(Path("unused")), "s1")


if __name__ == "__main__":
    unittest.main()
