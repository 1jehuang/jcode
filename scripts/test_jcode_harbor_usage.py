"""Exercise both Harbor adapters without a Harbor install, credentials or a container."""

import importlib
import json
import os
from pathlib import Path
import runpy
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, patch

if __package__:
    from .jcode_harbor_usage import load_final_payload, usage_counts
else:
    from jcode_harbor_usage import load_final_payload, usage_counts


LATEST = {"input_tokens": 5, "output_tokens": 1, "cache_read_input_tokens": 2}
TOTAL = {
    "input_tokens": 15,
    "output_tokens": 4,
    "prompt_tokens": 25,
    "cache_creation_input_tokens": 10,
    "metered_cost_nanos": 58,
}


class UsageCountTests(unittest.TestCase):
    def test_explicit_unknown_or_invalid_run_never_falls_back_to_latest(self):
        for total in (
            None,
            "invalid",
            {"input_tokens": 1},
            {**TOTAL, "input_tokens": -1},
            {**TOTAL, "output_tokens": False},
            {**TOTAL, "partial": True},
        ):
            with self.subTest(total=total):
                fields = {"usage": LATEST, "run_usage": total}
                self.assertEqual(usage_counts(fields), (None, None, None))

    def test_legacy_counters_are_independent_and_ttls_are_not_extra_tokens(self):
        split = {"five_minutes": 1, "one_hour": 2}
        fields = {**LATEST, "cache_creation_input_tokens": 3, "cache_write_ttls": split}
        self.assertEqual(usage_counts({"usage": fields}), (5, 1, 5))
        self.assertEqual(usage_counts({"usage": LATEST}), (5, 1, 2))
        self.assertEqual(usage_counts({"usage": {"cache_creation_input_tokens": 0}}), (None, None, 0))
        self.assertEqual(usage_counts({"usage": {"cache_read_input_tokens": True}}), (None, None, None))
        self.assertEqual(usage_counts({}), (None, None, None))

    def test_zero_run_has_no_implied_cache_count(self):
        zero = {"input_tokens": 0, "output_tokens": 0, "metered_cost_nanos": 0}
        self.assertEqual(usage_counts({"run_usage": zero}), (0, 0, None))

    def test_snapshots_without_done_are_not_totals(self):
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp)
            (output / "events.ndjson").write_text('{"type":"tokens","input":5}\n' * 2)
            self.assertIsNone(load_final_payload(output))
            self.assertFalse((output / "result.json").exists())


class FakeAgent:
    def __init__(self, logs_dir, model_name):
        self.logs_dir = logs_dir


class HarborAdapterTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.output = self.root / "jcode-output"
        self.output.mkdir()
        self.environment = SimpleNamespace(
            upload_file=AsyncMock(),
            download_dir=AsyncMock(),
            exec=AsyncMock(return_value=SimpleNamespace(stdout="", stderr="", return_code=0)),
        )
        fixture = self.root / "fixture"
        fixture.touch()
        env = {
            "HOME": temp.name,
            "JCODE_HARBOR_BINARY": str(fixture),
            "JCODE_HARBOR_OPENAI_AUTH": str(fixture),
            "JCODE_HARBOR_ANTHROPIC_ENV": str(fixture),
            "JCODE_HARBOR_CA_BUNDLE": str(fixture),
        }
        stubs = {
            "harbor.agents.base": SimpleNamespace(BaseAgent=FakeAgent),
            "harbor.environments.base": SimpleNamespace(BaseEnvironment=object),
            "harbor.models.agent.context": SimpleNamespace(AgentContext=object),
        }
        for mock in (patch.dict(os.environ, env, clear=True), patch.dict(sys.modules, stubs)):
            mock.start()
            self.addCleanup(mock.stop)

    def adapter_classes(self):
        scripts = Path(__file__).resolve().parent
        for stem, name in (
            ("jcode_harbor_agent", "JcodeHarborAgent"),
            ("jcode_harbor_claude_agent", "JcodeClaudeHarborAgent"),
        ):
            # Direct script execution and both benchmark launchers use scripts/.
            with patch.object(sys, "path", [str(scripts), *sys.path]):
                yield runpy.run_path(str(scripts / f"{stem}.py"))[name]
                yield getattr(importlib.import_module(stem), name)
            with patch.object(sys, "path", [str(scripts.parent), *sys.path]):
                yield getattr(importlib.import_module(f"scripts.{stem}"), name)

    async def test_last_done_and_cached_json_in_both_adapters(self):
        for cls in self.adapter_classes():
            agent = cls(self.root)
            for fields, expected in (
                ({"usage": LATEST, "run_usage": TOTAL}, (15, 4, 10)),
                ({"usage": LATEST, "run_usage": None}, (None, None, None)),
                ({"usage": {"cache_creation_input_tokens": 3}}, (None, None, 3)),
                ({"usage": LATEST}, (5, 1, 2)),
            ):
                with self.subTest(adapter=cls.__module__, fields=fields):
                    (self.output / "result.json").unlink(missing_ok=True)
                    stream = self.output / "events.ndjson"
                    done = {"type": "done", **fields}
                    stream.write_text(
                        '{"type":"done"}\n{"type":"tokens","input":99}\n' + json.dumps(done)
                    )
                    for _ in range(2):
                        context = SimpleNamespace()
                        await agent.run("fixture", self.environment, context)
                        counts = context.n_input_tokens, context.n_output_tokens, context.n_cache_tokens
                        self.assertEqual(counts, expected)
                        result = context.metadata["jcode_result"]
                        for key, value in fields.items():
                            self.assertEqual(result[key], value)
                        # The second pass must reload the saved result, not the event stream.
                        stream.unlink(missing_ok=True)


if __name__ == "__main__":
    unittest.main()
