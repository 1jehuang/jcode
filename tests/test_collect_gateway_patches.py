#!/usr/bin/env python3
"""Offline gateway collection tests. Only the byte-limiting awk filter runs for real."""
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import collect_gateway_patches as gateway

INSTANCE = "i-0123456789abcdef0"
REGION = "us-east-1"
NOW = 1780000000123456
SUCCESS = ("New connections: jcode-serverless-genroll29fff2f8f on 8842. "
           "Cooperative drain: jcode-serverless-genroll096400a9a on 8841.")


def row(index, message=SUCCESS, timestamp=NOW + 1):
    return {"__CURSOR": f"s=abc;i={index:x};b=def", "__REALTIME_TIMESTAMP": str(timestamp),
            "MESSAGE": message}


class GatewayCollectionTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(dir=os.environ.get("JCODE_SCRATCH_DIR"))
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name) / "patch-releases"
        self.cursor = self.root / "gateway-cursor.json"
        self.rows = []
        self.starts = []
        self.fail_page = None

    def remote(self, instance, region, command):
        self.assertEqual((instance, region), (INSTANCE, REGION))
        if command == "date +%s%6N":
            return f"{NOW}\n"
        shell = shlex.split(command)
        self.assertEqual(shell[:-1], ["bash", "-o", "pipefail", "-c"])
        query, limiter = shell[-1].split(" | ")
        *args, start = shlex.split(query)
        self.assertEqual(args, ["journalctl", "-u", "jcode-serverless-roll.service", "--no-pager",
                                "--quiet", "-o", "json", "--output-fields=MESSAGE"])
        self.starts.append(start)
        if len(self.starts) == self.fail_page:
            raise TimeoutError("SSM outage")
        rows = self.rows
        if start.startswith("--cursor="):
            cursor = start.split("=", 1)[1]
            rows = rows[next((i for i, r in enumerate(rows) if r["__CURSOR"] == cursor), 0):]
        else:
            self.assertEqual(start, f"--since=@{NOW // 1_000_000}")
        page = subprocess.run(["bash", "-c", limiter], check=True, text=True, capture_output=True,
                              input="".join(json.dumps(r) + "\n" for r in rows)).stdout
        self.assertLess(len(page.encode()), 24000)
        return page

    def invoke(self, *options, remote=None):
        argv = ["collect_gateway_patches.py", "--root", str(self.root), "--instance-id", INSTANCE,
                "--region", REGION, *options]
        with patch.object(sys, "argv", argv), patch.object(gateway, "ssm", remote or self.remote):
            gateway.main()

    def events(self):
        return list((self.root / "events").glob("*.json"))

    def test_remote_boundary_exact_success_only_and_no_reset(self):
        with self.assertRaises(FileNotFoundError):
            self.invoke()
        self.invoke("--initialize")
        self.assertEqual(self.starts, [])
        self.assertEqual(self.events(), [])
        self.rows = [row(1, timestamp=NOW - 1), row(2, timestamp=NOW), row(3),
                     row(4, SUCCESS.replace("Cooperative", "Natural").replace("29fff2f8f", "a" * 40))]
        bad = ["Roll failed (Refused).", "Previous route restored. Both gateways retained.",
               "failed: " + SUCCESS, SUCCESS + "\n", SUCCESS[:-1], SUCCESS.lower(),
               SUCCESS.replace("Cooperative", "Forced"), SUCCESS.replace("29fff2f8f", "abcdef"),
               SUCCESS.replace("29fff2f8f", "A" * 9), SUCCESS.replace("29fff2f8f", "e" * 41),
               SUCCESS.replace("096400a9a", "29fff2f8f"), SUCCESS.replace("8842", "65536"),
               SUCCESS.replace("8842", "8841"), SUCCESS.replace("8841", "0"), None, [1, 2, 3]]
        self.rows += [row(i, message) for i, message in enumerate(bad, 5)]
        self.invoke()
        self.assertEqual(len(self.events()), 2)
        revisions = set()
        for path in self.events():
            event = json.loads(path.read_text())
            self.assertRegex(path.stem, r"^gateway-[0-9a-f]{64}$")
            self.assertEqual(event, {"id": path.stem, "kind": "gateway", "created_us": NOW + 1,
                                     "revision": event["revision"], "notes": ""})
            revisions.add(event["revision"])
        self.assertEqual(revisions, {"29fff2f8f", "a" * 40})
        checkpoint = self.cursor.read_bytes()
        with self.assertRaisesRegex(ValueError, "already initialized"):
            self.invoke("--initialize")
        self.assertEqual(checkpoint, self.cursor.read_bytes())

    def test_idle_poll_and_corrupt_or_wrong_source_cursor(self):
        self.invoke("--initialize")
        state = json.loads(self.cursor.read_text())
        self.invoke()
        self.assertEqual(state, json.loads(self.cursor.read_text()))
        for change in ({"start_us": 0}, {"region": "us-west-2"}, {"instance": "i-other"}, {"cursor": None}):
            self.cursor.write_text(json.dumps(dict(state, **change)))
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.invoke()
        self.assertEqual(len(self.starts), 1)

    def test_outage_during_large_backlog_same_timestamp_and_rotation(self):
        self.invoke("--initialize")
        self.rows = [row(i) for i in range(250)]
        self.fail_page = 2
        with self.assertRaises(TimeoutError):
            self.invoke()
        self.assertTrue(0 < len(self.events()) < len(self.rows))
        self.invoke()
        self.assertEqual(self.starts[1], self.starts[2])
        self.assertEqual(len(self.events()), 250)
        self.rows = [row(250), row(251)]  # Previous cursor aged out.
        self.invoke()
        self.invoke()  # Inclusive last entry is not a new event.
        self.assertEqual(len(self.events()), 252)

    def test_first_guarded_roll_from_legacy_generation(self):
        self.invoke('--initialize')
        self.rows = [row(1, 'New connections: jcode-serverless-genroll123456789 on 8804. '
                            'Natural drain: jcode-serverless-gen20261212clock on 8803.')]
        self.invoke()
        event, = self.events()
        self.assertEqual(json.loads(event.read_text())['revision'], '123456789')

    def test_crash_after_receipt_before_checkpoint_does_not_republish(self):
        self.invoke("--initialize")
        before = self.cursor.read_bytes()
        self.rows = [row(1)]
        replace = os.replace

        def crash(source, target):
            if target == self.cursor:
                raise OSError("disk full")
            replace(source, target)

        with patch.object(os, "replace", crash), self.assertRaises(OSError):
            self.invoke()
        self.assertEqual(before, self.cursor.read_bytes())
        event, = self.events()
        inode = event.stat().st_ino
        self.invoke()
        self.assertEqual(self.events(), [event])
        self.assertEqual(event.stat().st_ino, inode)
        self.assertNotEqual(before, self.cursor.read_bytes())

    def test_bad_remote_time_or_incomplete_page_never_advances(self):
        with self.assertRaises(ValueError):
            self.invoke("--initialize", remote=lambda *_: "1234")
        self.assertFalse(self.cursor.exists())
        self.invoke("--initialize")
        before = self.cursor.read_bytes()
        for data in ("", "MORE\n", json.dumps(row(1)) + "\n", "{\nDONE\n",
                     json.dumps(row(1, timestamp="not-a-time")) + "\nDONE\n"):
            with self.subTest(data=data), self.assertRaises(ValueError):
                self.invoke(remote=lambda *_: data)
            self.assertEqual(before, self.cursor.read_bytes())
            self.assertEqual(self.events(), [])

    def test_aws_run_shell_script_wait_and_check_result(self):
        result = {"Status": "Success", "ResponseCode": 0, "StandardOutputContent": "DONE\n",
                  "StandardErrorContent": ""}
        for change in ({}, {"Status": "Failed"}, {"ResponseCode": 1}, {"StandardErrorContent": "error"}):
            with self.subTest(change=change), patch.object(subprocess, "run") as aws:
                aws.side_effect = [subprocess.CompletedProcess([], 0, body) for body in (
                    '{"Command":{"CommandId":"cmd"}}', "", json.dumps(dict(result, **change)))]
                if change:
                    with self.assertRaises(RuntimeError):
                        gateway.ssm(INSTANCE, REGION, "date +%s%6N")
                else:
                    self.assertEqual(gateway.ssm(INSTANCE, REGION, "date +%s%6N"), "DONE\n")
                send, wait, get = (call.args[0] for call in aws.call_args_list)
                self.assertEqual(send[:7], ["aws", "ssm", "send-command", "--instance-ids", INSTANCE,
                                            "--document-name", "AWS-RunShellScript"])
                self.assertEqual(json.loads(send[8]), {"commands": ["date +%s%6N"]})
                self.assertEqual(wait[2:4], ["wait", "command-executed"])
                self.assertEqual(get[2:], ["get-command-invocation", "--command-id", "cmd", "--instance-id",
                                           INSTANCE, "--region", REGION, "--output", "json"])


if __name__ == "__main__":
    unittest.main()
