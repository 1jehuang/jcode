#!/usr/bin/env python3
"""Offline Linux PSS after five turns: python3 scripts/bench_workload_pss.py PATH/TO/jcode

Real agent loops, tool execution and (with --interactive) terminals. Only model
responses are scripted. No external network access, account or competitor benchmark.
Uses the same namespace requirements as bench_session_pss.py. JSON on stdout.
"""

import argparse
import json
import os
import statistics
import subprocess
import sys
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench_session_pss as bench
from bench_headless_memory import TURNS, debug_cmd


TOOLS = [
    ("bash", {"command": "ls -A | wc -l", "intent": "Count directory entries."}, "2"),
    ("read", {"file_path": "README.md", "limit": 20, "intent": "Read the title."}, "PSS fixture"),
    ("agentgrep", {"mode": "grep", "query": "fn main", "paths_only": True,
                   "intent": "Find entry points."}, "main.rs"),
]
ANSWERS = ["2", "PSS fixture", "1", "This project has a Rust entry point and a README.", "done"]
DEBUG_SOCKET = str(bench.pool.RUNTIME / "bench-debug.sock")


def response(messages):
    """Select from the request history, not a global counter shared by concurrent agents."""
    user = next((m for m in reversed(messages) if m["role"] == "user"
                 and "tool_result" not in json.dumps(m["content"])), None)
    turn = next((i for i, prompt in enumerate(TURNS) if user and prompt in json.dumps(user)), None)
    if turn is None:  # Background title requests are not agent turns.
        return {"type": "text", "text": "Fixture review"}
    if turn < len(TOOLS):
        name, args, expected = TOOLS[turn]
        if user is messages[-1]:
            return {"type": "tool_use", "id": "toolu_" + uuid.uuid4().hex, "name": name, "input": args}
        result = next(b for b in messages[-1]["content"] if b["type"] == "tool_result")
        assert not result.get("is_error") and expected in result["content"], result
    return {"type": "text", "text": ANSWERS[turn]}


def stream(model, block):
    tool = block["type"] == "tool_use"
    start = block | ({"input": {}} if tool else {"text": ""})
    delta = ({"type": "input_json_delta", "partial_json": json.dumps(block["input"])}
             if tool else {"type": "text_delta", "text": block["text"]})
    events = [
        ("message_start", dict(message=dict(type="message", id="msg_" + uuid.uuid4().hex,
             role="assistant", model=model, content=[], usage=dict(input_tokens=100, output_tokens=1)))),
        ("content_block_start", dict(index=0, content_block=start)),
        ("content_block_delta", dict(index=0, delta=delta)),
        ("content_block_stop", dict(index=0)),
        ("message_delta", dict(delta=dict(stop_reason="tool_use" if tool else "end_turn"),
                               usage=dict(output_tokens=20))),
        ("message_stop", {}),
    ]
    return "".join(f"event: {kind}\ndata: {json.dumps(dict(type=kind, **data))}\n\n"
                   for kind, data in events).encode()


class Model(BaseHTTPRequestHandler):
    def do_POST(self):
        if not self.path.startswith("/v1/messages"):
            return self.send_error(404)
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        data = stream(request["model"], response(request["messages"]))
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass


def validate_history(history):
    """Check every session, not just overall counts or an idle process tree."""
    assert [m["content"] for m in history if m["role"] == "user"] == TURNS
    assert [m["content"] for m in history if m["role"] == "assistant"] == ANSWERS
    results = [m for m in history if m["role"] == "tool"]
    assert len(results) == len(TOOLS)
    for row, (name, _, expected) in zip(results, TOOLS, strict=True):
        assert row["tool_data"]["name"] == name and expected in row["content"], row
    # A successful TUI call omits the headless shell's exit-code footer.
    assert results[0]["content"].strip() in ("2", "2\n\n--- Command finished with exit code: 0 ---")


def command(cmd, session=None):
    return debug_cmd(DEBUG_SOCKET, cmd, session, timeout=25)


def sample(binary, n, interactive):
    client, digest = bench.prepare_client(binary)
    (bench.WORK / "README.md").write_text("# PSS fixture\n")
    (bench.WORK / "main.rs").write_text('fn main() { println!("Hello"); }\n')
    base, _, env = bench.start_fixture(Model)
    env.update(ANTHROPIC_BASE_URL=base + "/v1", JCODE_TEMP_SERVER="1", JCODE_SERVER_OWNER_PID="1")
    argv = [client, "--no-update", "--no-selfdev"]
    roles = {}
    if interactive:
        companion = bench.start([*argv, "companion"], env)
        assert bench.cli.wait_for_socket(str(bench.pool.RUNTIME / "jcode-companion.sock"), 10)
        roles[companion.pid] = "companion"
    server = bench.start([*argv, "serve", "--socket", bench.LOCAL_SOCKET], env)
    assert bench.cli.wait_for_socket(DEBUG_SOCKET, 12)
    roles[server.pid] = "daemon"
    sessions = {}
    for _ in range(n):
        if interactive:
            terminal = bench.Terminal([*argv, "--socket", bench.LOCAL_SOCKET, "--model", bench.pool.SONNET], env)
            assert terminal.probe()["pid"] == server.pid
            os.write(terminal.master, b"\x15")  # Clear the readiness probe.
            roles[terminal.proc.pid] = "tui"
            sessions[terminal.session] = terminal
        else:
            sid = json.loads(command(f"create_session:{bench.WORK}"))["session_id"]
            command(f"set_model:{bench.pool.SONNET}", sid)
            sessions[sid] = None
    assert len(sessions) == n
    time.sleep(1)

    def submit(sid, prompt, expected):
        term = sessions[sid]
        if not term:
            command("message:" + prompt, sid)
        else:
            os.write(term.master, prompt.encode())
            time.sleep(0.1)
            os.write(term.master, b"\r")

        def finished():
            actual = command("last_response", sid).strip()
            assert actual == expected, (sid, actual, expected)

        bench.pool.eventually(finished, timeout=20)

    with ThreadPoolExecutor(max_workers=n) as workers:
        for prompt, expected in zip(TURNS, ANSWERS, strict=True):
            pending = [workers.submit(submit, sid, prompt, expected) for sid in sessions]
            for future in pending:
                future.result()
            time.sleep(1)
    # Validate after measuring so diagnostic serialization cannot inflate PSS.
    result = bench.measure(roles)
    members = json.loads(command("swarm:members"))
    assert len(members) == n and {m["session_id"] for m in members} == sessions.keys()
    assert all(m["is_headless"] != interactive and m["live_attachments"] == int(interactive) for m in members)
    info = json.loads(command("server:memory"))["sessions"]
    assert info["live_count"] == n
    rows = info["top_by_json_bytes"]
    assert {r["session_id"] for r in rows} == sessions.keys()
    assert all(r["provider"] == "Claude" and r["model"] == bench.pool.SONNET for r in rows), rows[:1]
    for sid in sessions:
        validate_history(json.loads(command("history", sid)))
    return result | dict(sha256=digest, sessions=n, tool_results=len(TOOLS) * n)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--interactive", action="store_true")
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--_count", type=int, choices=(1, 10), help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.repeats < 1:
        parser.error("--repeats must be positive")
    if args._count:
        print(json.dumps(sample(args.binary, args._count, args.interactive)))
        return
    argv = [sys.executable, "-I", __file__, str(args.binary)]
    if args.interactive:
        argv.append("--interactive")
    runs = []
    digest = None
    for i in range(args.repeats):
        run = {}
        for n in ((1, 10) if i % 2 == 0 else (10, 1)):
            trial = json.loads(subprocess.check_output([*argv, "--_count", str(n)],
                                                        env={"PATH": os.defpath}, timeout=180))
            if digest and digest != trial["sha256"]:
                raise RuntimeError("binary changed during benchmark")
            digest = trial["sha256"]
            run[f"p{n}"] = trial
        p1, p10 = run["p1"]["total_mib"], run["p10"]["total_mib"]
        run["marginal_mib"] = (p10 - p1) / 9
        print(f"{i+1}: P1={p1:.2f} P10={p10:.2f} (P10-P1)/9={run['marginal_mib']:.3f} MiB", file=sys.stderr)
        runs.append(run)
    print(json.dumps(dict(mode="interactive" if args.interactive else "headless", turns=len(TURNS),
                          model="scripted", memory_enabled=False, runs=runs,
                          median_marginal_mib=statistics.median(r["marginal_mib"] for r in runs)), indent=2))


if __name__ == "__main__":
    main()
