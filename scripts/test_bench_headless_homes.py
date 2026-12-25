#!/usr/bin/env python3
"""Offline test for the tool homes bench_headless_memory.py prepares. Uses a made-up login."""

import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import bench_headless_memory


class ProvisionOpenAIHomes(unittest.TestCase):
    def test_refresh_token_is_never_copied(self):
        with tempfile.TemporaryDirectory() as temp:
            root, home = Path(temp) / "bench", Path(temp) / "home"
            (home / ".jcode").mkdir(parents=True)
            (home / ".jcode/openai-auth.json").write_text(json.dumps({
                "active_openai_account": "a", "openai_accounts": [{
                    "label": "a", "id_token": "id", "access_token": "access-secret",
                    "refresh_token": "refresh-secret", "account_id": "x", "expires_at": 1}]}))
            env = {k: v for k, v in os.environ.items() if k != "OPENAI_API_KEY"}
            with patch.dict(os.environ, dict(env, HOME=str(home)), clear=True):
                bench_headless_memory.provision_openai_homes(root, None)
            files = [path.read_text() for path in root.rglob("auth.json")]
        self.assertEqual(len(files), 3)
        for text in files:
            self.assertIn("access-secret", text)
            self.assertNotIn("refresh-secret", text)


if __name__ == "__main__":
    unittest.main()
