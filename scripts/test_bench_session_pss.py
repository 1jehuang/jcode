"""Fast offline checks for bench_session_pss, without an executable or namespaces."""

import termios
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

if __package__:
    from . import bench_session_pss as bench
else:
    import bench_session_pss as bench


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
