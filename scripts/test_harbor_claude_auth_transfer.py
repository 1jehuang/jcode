"""Exercise the actual Harbor setup method with a private fake transport."""
import ast
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest


class HarborClaudeAuthTransfer(unittest.IsolatedAsyncioTestCase):
    async def test_uploaded_auth_excludes_local_proofs_and_keeps_source_unchanged(self):
        source = Path(__file__).with_name("jcode_harbor_claude_agent.py")
        tree = ast.parse(source.read_text())
        agent = next(node for node in tree.body if isinstance(node, ast.ClassDef))
        setup = next(node for node in agent.body if isinstance(node, ast.AsyncFunctionDef) and node.name == "setup")
        namespace = dict(json=json, Path=Path, tempfile=tempfile, BaseEnvironment=object,
                         JCODE_BINARY="fake-binary", CA_BUNDLE="fake-ca", OPENSSL_RUNTIME_LIBS=[])
        for name in ("HOME", "RUNTIME", "INPUT", "OUTPUT", "BINARY", "LIB_DIR", "CA_BUNDLE"):
            namespace[f"IN_CONTAINER_{name}"] = f"/private/{name.lower()}"
        exec(compile(ast.Module(body=[setup], type_ignores=[]), str(source), "exec"), namespace)
        with tempfile.TemporaryDirectory() as root:
            root = Path(root)
            original = root / "original-auth.json"
            for public in ({"anthropic": {"access": "legacy", "refresh": "legacy-r", "expires": 123}},
                           {"anthropic_accounts": [{"label": "claude-otter", "access": "saved", "refresh": "saved-r"}],
                            "active_anthropic_account": "claude-otter"}):
                auth = dict(public, _claude_source_bindings={"private-source-key": {"record_id": "local-only"}})
                original.write_text(json.dumps(auth))
                before = original.read_bytes()
                uploaded = []

                class Environment:
                    async def exec(self, *args, **kwargs):
                        return SimpleNamespace(stdout="", stderr="", return_code=0)

                    async def upload_file(self, path, destination):
                        if destination.endswith("/auth.json"):
                            payload = json.loads(path.read_text())
                            self_test.assertNotIn("_claude_source_bindings", payload)
                            self_test.assertNotEqual(path, original)
                            self_test.assertEqual(path.stat().st_mode & 0o777, 0o600)
                            uploaded.append((path, payload))

                self_test = self
                await namespace["setup"](SimpleNamespace(_claude_auth=original, logs_dir=root), Environment())
                self.assertEqual(len(uploaded), 1)
                self.assertEqual(uploaded[0][1], public)
                self.assertFalse(uploaded[0][0].exists())
                self.assertEqual(original.read_bytes(), before)


if __name__ == "__main__":
    unittest.main()
