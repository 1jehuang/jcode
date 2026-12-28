"""Fast offline checks for bench_session_pss, without an executable or namespaces."""

import termios
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

if __package__:
    from . import bench_session_pss as bench, bench_workload_pss as workload
else:
    import bench_session_pss as bench
    import bench_workload_pss as workload


class SessionPssTests(unittest.TestCase):
    def test_rejects_fallback_duplicate_unready_and_used_sessions(self):
        row = dict(session_id="a", provider="serverless", model=bench.pool.SONNET,
                   working_dir=str(bench.WORK), status="ready", is_processing=False,
                   token_usage={"input": 0, "output": 0})
        clients = [{"session_id": "a"}]
        bench.validate_sessions(["a"], clients, [row], "serverless")
        for change in ({"provider": "Claude"}, {"model": "wrong"}, {"session_id": "b"},
                       {"status": "starting"}, {"token_usage": {"input": 1, "output": 0}}):
            with self.subTest(change=change), self.assertRaises(AssertionError):
                bench.validate_sessions(["a"], clients, [row | change], "serverless")
        with self.assertRaises(AssertionError):
            bench.validate_sessions(["a", "a"], clients * 2, [row] * 2, "serverless")
        with self.assertRaises(AssertionError):
            bench.validate_sessions(["a"], [{"session_id": "b"}], [row], "serverless")

    @patch.object(Path, "is_socket", return_value=True)
    @patch.object(termios, "tcgetattr")
    @patch.object(bench.os, "write")
    def test_probe_requires_matching_attachment_raw_pty_and_new_echo(self, write, attrs, _socket):
        terminal = Mock(master=7, socket="bench.sock", tail=b"splash")
        terminal.attached.return_value = {"socket_path": "other.sock"}
        with self.assertRaises(AssertionError):
            bench.Terminal.probe(terminal)
        terminal.attached.return_value = {"socket_path": terminal.socket}
        attrs.return_value = [0, 0, 0, termios.ECHO]
        with self.assertRaisesRegex(AssertionError, "raw mode"):
            bench.Terminal.probe(terminal)
        attrs.return_value = [0] * 4
        terminal.echoed.is_set.return_value = True
        with self.assertRaisesRegex(AssertionError, "before input"):
            bench.Terminal.probe(terminal)
        write.assert_not_called()
        terminal.echoed.is_set.return_value = terminal.echoed.wait.return_value = False
        with self.assertRaisesRegex(AssertionError, "no post-attach input echo"):
            bench.Terminal.probe(terminal)
        write.assert_called_once_with(7, bench.cli.PROBE.encode())
        self.assertNotIn(b"\r", write.call_args.args[1])
        self.assertNotIn(b"\n", write.call_args.args[1])

    @patch.object(bench.cli.os, "write")
    def test_geometry_queries_preserve_default_and_follow_live_pty(self, write):
        for size, pixels, cells in [
            (None, b"\x1b[4;600;800t", b"\x1b[8;24;80t"),
            ((133, 42), b"\x1b[4;672;1064t", b"\x1b[8;42;133t"),
        ]:
            write.reset_mock()
            tail = bench.cli.reply_queries(7, b"a\x1b[14tb\x1b[18tc", size=size)
            self.assertEqual(tail, b"abc")
            self.assertEqual([c.args for c in write.call_args_list], [(7, pixels), (7, cells)])

    def test_resize_medians_pair_by_run_and_reject_mismatched_viewports(self):
        def sample(total, step):
            rows = [dict(size=list(size), total_mib=total + step * i)
                    for i, size in enumerate(workload.resize.SIZES)]
            return rows[0] | {"resize": rows[1:]}

        # At the initial size the median difference is 27, not 127 - 110.
        runs = [dict(p1=sample(one, 0), p10=sample(ten, 9))
                for one, ten in [(100, 127), (110, 119), (120, 156)]]
        self.assertEqual(workload.resize.medians(runs),
                         {"160x50": 3, "133x42": 4, "102x32": 5, "80x24": 6})
        runs[0]["p10"]["resize"].reverse()
        with self.assertRaises(AssertionError):
            workload.resize.medians(runs)

    def test_scripted_requests_are_per_conversation_and_fail_closed(self):
        one = [{"role": "user", "content": workload.TURNS[0]}]
        two = [{"role": "user", "content": workload.TURNS[1]}]
        self.assertEqual(workload.response(two)["name"], "read")
        self.assertEqual(workload.response(one)["name"], "bash")
        block = {"type": "tool_result", "content": "# PSS fixture"}
        two.append({"role": "user", "content": [block]})
        self.assertEqual(workload.response(two)["text"], workload.ANSWERS[1])
        block["is_error"] = True
        with self.assertRaises(AssertionError):
            workload.response(two)
        self.assertEqual(workload.response(one)["name"], "bash")

    def test_history_requires_every_turn_and_valid_tool_results(self):
        rows = [{"role": "user", "content": p} for p in workload.TURNS]
        rows += [{"role": "assistant", "content": a} for a in workload.ANSWERS]
        rows += [{"role": "tool", "tool_data": {"name": name}, "content": result}
                 for name, _, result in workload.TOOLS]
        workload.validate_history(rows)
        rows[-3]["content"] = "2\n\n--- Command finished with exit code: 0 ---"
        workload.validate_history(rows)
        for invalid in [rows[1:], rows[:-1], rows[:5] + rows[6:]]:
            with self.assertRaises(AssertionError):
                workload.validate_history(invalid)
        rows[-3]["content"] = "wrong\nexit code: 2"
        with self.assertRaises(AssertionError):
            workload.validate_history(rows)

    def test_workload_requires_expected_provider_and_distinct_fixture_gateway(self):
        local = dict(provider="Claude", sha256="client")
        hosted = dict(provider="serverless", sha256="client", gateway_sha256="fixture")
        self.assertEqual(workload.trial_identity(local, False), ("client", None))
        self.assertEqual(workload.trial_identity(hosted, True), ("client", "fixture"))
        for trial, expect_hosted in [
            (local, True), (hosted, False), (hosted | {"provider": "Claude"}, True),
            (hosted | {"gateway_sha256": "client"}, True), (hosted | {"gateway_sha256": None}, True),
            (local | {"gateway_sha256": "fixture"}, False),
        ]:
            with self.subTest(trial=trial), self.assertRaises(RuntimeError):
                workload.trial_identity(trial, expect_hosted)

    def test_counts_detached_processes_but_not_harness_or_gateway(self):
        roles = {2: "tui", 3: "daemon", 4: "companion", 5: "gateway"}
        paths = [Path(f"/proc/{pid}") for pid in range(1, 7)]
        with patch.object(Path, "glob", return_value=paths), patch.object(bench.cli, "read_pss_mb", float):
            sample = bench.measure(roles)
            self.assertEqual(sample["total_mib"], 2 + 3 + 4 + 6)
            self.assertNotIn(1, sample["processes"])
            self.assertEqual(sample["processes"][6]["role"], "other")
            with self.assertRaises(AssertionError):
                bench.measure(roles | {7: "tui"})


if __name__ == "__main__":
    unittest.main()
