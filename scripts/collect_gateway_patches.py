#!/usr/bin/env python3
"""Collect successful gateway rolls from the host journal. Initialize once, without backfill."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import tempfile


EPOCH_US = re.compile(r"[1-9][0-9]{15}")
SUCCESS = re.compile(
    r"New connections: jcode-serverless-genroll([0-9a-f]{7,40}) on ([1-9][0-9]{0,4})\. "
    r"(?:Cooperative|Natural) drain: jcode-serverless-gen(roll[0-9a-f]{7,40}|[0-9][a-z0-9]{0,63}) "
    r"on ([1-9][0-9]{0,4})\."
)


def ssm(instance, region, command):
    def aws(*args):
        return subprocess.run(
            ["aws", "ssm", *args, "--region", region, "--output", "json"],
            env=dict(os.environ, AWS_PAGER=""), capture_output=True, text=True,
            check=True, timeout=120,
        ).stdout

    sent = json.loads(aws("send-command", "--instance-ids", instance,
                          "--document-name", "AWS-RunShellScript",
                          "--parameters", json.dumps({"commands": [command]})))
    invocation = ("--command-id", sent["Command"]["CommandId"], "--instance-id", instance)
    aws("wait", "command-executed", *invocation)
    result = json.loads(aws("get-command-invocation", *invocation))
    if result["Status"] != "Success" or result["ResponseCode"] != 0 or result["StandardErrorContent"]:
        raise RuntimeError("SSM journal read failed")
    return result["StandardOutputContent"]


def journal_page(state):
    # Seek inclusively: a rotated-out cursor must not cost us the next available entry.
    cursor = state["cursor"]
    start = f"--cursor={cursor}" if cursor else f"--since=@{state['start_us'] // 1_000_000}"
    # SSM only returns the first 24,000 characters. Page oldest first, with a
    # required trailer so transport truncation cannot masquerade as end of journal.
    command = (
        "journalctl -u jcode-serverless-roll.service --no-pager --quiet -o json "
        f"--output-fields=MESSAGE {shlex.quote(start)} | "
        "LC_ALL=C awk '{n += length($0)+1; if (n <= 22000) print} "
        "END {print (n > 22000 ? \"MORE\" : \"DONE\")}'"
    )
    output = ssm(state["instance"], state["region"], shlex.join(["bash", "-o", "pipefail", "-c", command]))
    lines = output.rstrip("\n").split("\n")
    trailer = lines.pop()
    if trailer not in ("MORE", "DONE"):
        raise ValueError("incomplete SSM journal response")
    return [json.loads(line) for line in lines], trailer == "MORE"


def receipt(row, state):
    timestamp = row["__REALTIME_TIMESTAMP"]
    if not isinstance(timestamp, str) or not EPOCH_US.fullmatch(timestamp):
        raise ValueError("invalid journal timestamp")
    message = row.get("MESSAGE")
    match = SUCCESS.fullmatch(message) if isinstance(message, str) else None
    if not match or int(timestamp) <= state["start_us"]:
        return None
    revision, target, previous, port = match.groups()
    if previous == f"roll{revision}" or not (int(port) < int(target) <= min(65535, int(port) + 32)):
        return None
    identity = f"{state['instance']}:{row['__CURSOR']}".encode()
    return {"id": "gateway-" + hashlib.sha256(identity).hexdigest(), "kind": "gateway",
            "revision": revision, "created_us": int(timestamp), "notes": ""}


def atomic_json(path, data):
    tmp = tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False)
    try:
        with tmp:
            json.dump(data, tmp)
            tmp.write("\n")
            tmp.flush()
            os.fsync(tmp.fileno())
        os.replace(tmp.name, path)
        fd = os.open(path.parent, os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
    finally:
        Path(tmp.name).unlink(missing_ok=True)


def collect(root, instance, region, initialize):
    checkpoint = root / "gateway-cursor.json"
    if initialize:
        if checkpoint.exists():
            raise ValueError("gateway cursor already initialized")
        now = ssm(instance, region, "date +%s%6N").strip()
        if not EPOCH_US.fullmatch(now):
            raise ValueError("invalid gateway time")
        atomic_json(checkpoint, {"instance": instance, "region": region, "start_us": int(now), "cursor": ""})
        return

    state = json.loads(checkpoint.read_text())
    if ((state["instance"], state["region"]) != (instance, region)
            or not isinstance(state["cursor"], str) or not isinstance(state["start_us"], int)
            or not EPOCH_US.fullmatch(str(state["start_us"]))):
        raise ValueError("invalid or mismatched gateway cursor")
    events = root / "events"
    events.mkdir(exist_ok=True)
    while True:
        rows, more = journal_page(state)
        last = state["cursor"]
        for row in rows:
            last = row["__CURSOR"]
            if not isinstance(last, str) or not last:
                raise ValueError("missing journal cursor")
            event = receipt(row, state)
            if event:
                path = events / (event["id"] + ".json")
                if not path.exists():
                    atomic_json(path, event)
                elif json.loads(path.read_text()) != event:
                    raise ValueError("conflicting gateway receipt")
        # Permanent event files make retry safe even after a crash before this write.
        if last != state["cursor"]:
            state["cursor"] = last
            atomic_json(checkpoint, state)
        elif more:
            raise ValueError("gateway journal page made no progress")
        if not more:
            return


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--instance-id", required=True)
    parser.add_argument("--region", required=True)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--initialize", action="store_true")
    args = parser.parse_args()
    os.umask(0o077)
    args.root.mkdir(parents=True, exist_ok=True)
    fd = os.open(args.root, os.O_DIRECTORY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        collect(args.root, args.instance_id, args.region, args.initialize)
    finally:
        os.close(fd)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, RuntimeError, subprocess.SubprocessError) as error:
        raise SystemExit(f"Gateway collection failed: {error}")
