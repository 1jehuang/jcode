#!/usr/bin/env python3
"""Offline Linux fresh-session PSS: python3 scripts/bench_session_pss.py PATH/TO/jcode > runs.json

Requires Python 3.11+, unshare (user namespaces), mount, ip and smaps_rollup.
Each arm gets a fresh PID/net namespace, empty workspace and private tmpfs.
Measure all client-side processes, including one explicitly started companion
(test sessions suppress autostart). Exclude the harness and loopback gateway.
Probe input without Enter, never submit a turn. Summaries go to stderr.
"""

import argparse
import hashlib
import json
import os
import pty
import secrets
import shutil
import socket
import statistics
import subprocess
import sys
import termios
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path

# isolate() re-execs this file with Python's -I (no script directory on sys.path).
sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench_memory_cli as cli
import test_serverless_daemon_pool as pool


WORK = Path("/tmp/work")
LOCAL_SOCKET = str(pool.RUNTIME / "bench.sock")
GATEWAY = ("127.0.0.1", 8123)  # Only loopback exists in this arm's namespace.
ARMS = ("local", "serverless")


class Account(pool.Gateway):
    """Only the account API and vault are fakes, not the serverless gateway."""

    account_seen = threading.Event()
    imported = threading.Event()
    unexpected_post = threading.Event()

    def do_GET(self):
        if self.path == "/v1/me":
            self.account_seen.set()
            self.reply(account_id="bench", email="bench@example.invalid", tier="plus",
                       status="active", serverless={"limit_seconds": 3600})
        else:
            self.send_error(404)

    def do_POST(self):
        if self.path == "/v1/vault/import":
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            if body.get("credentials") == {"anthropic": pool.KEY}:
                self.imported.set()
                return self.reply(imported=1, providers=["anthropic"])
        self.unexpected_post.set()
        self.send_error(403)


def start(argv, env):
    return subprocess.Popen(argv, cwd=WORK, env=env, start_new_session=True,
                            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL)


def gateway(base, common):
    root = Path("/tmp/gateway")
    root.mkdir()
    (root / "tasks").mkdir()
    binary = shutil.copy("/tmp/jcode", root / "jcode")
    env = dict(common, HOME=str(root), TMPDIR=str(root / "tasks"), JCODE_HOME=str(root / ".jcode"),
               JCODE_RUNTIME_DIR=str(root / "run"), JCODE_ADMIN_TOKEN=secrets.token_hex(18),
               JCODE_PROXY_SIGNING_KEY=secrets.token_hex(32))
    addr = f"{GATEWAY[0]}:{GATEWAY[1]}"
    proc = start([binary, "server", "serverless-gateway", "--bind", addr,
                  "--storage-root", str(root / "store"), "--auth-proxy", base], env)
    pool.eventually(lambda: socket.create_connection(GATEWAY, timeout=1)).close()
    return proc, f"http://{addr}"


class Terminal(pool.Terminal):
    """Use the pool test's per-PID attachment records, with an 80x24 PTY by default."""

    def __init__(self, argv, env, *, size=None):
        self.size = size  # columns, rows
        self.echo_token = cli.PROBE
        self.cwd = WORK
        self.tail = b""
        self.echoed = threading.Event()
        self.master, slave = pty.openpty()
        termios.tcsetwinsize(slave, size[::-1] if size else (24, 80))
        self.proc = subprocess.Popen(argv, cwd=WORK, env=env, start_new_session=True,
                                     stdin=slave, stdout=slave, stderr=slave)
        os.close(slave)
        self.reader = threading.Thread(target=self.drain, daemon=True)
        self.reader.start()

    def drain(self):
        try:
            while chunk := os.read(self.master, 65536):
                self.tail = cli.reply_queries(self.master, self.tail + chunk, size=self.size)[-8192:]
                if self.echo_token in cli.strip_ansi(self.tail.decode(errors="replace")):
                    self.echoed.set()
        except OSError:  # PTY closed. attached() checks process liveness.
            return

    def probe(self):
        server = pool.eventually(self.attached)
        assert self.socket == server["socket_path"] and Path(self.socket).is_socket(), server
        # A visible startup screen or kernel line-discipline echo isn't readiness.
        flags = termios.tcgetattr(self.master)[3]
        assert not flags & (termios.ECHO | termios.ICANON), "terminal not in raw mode"
        assert not self.echoed.is_set(), "probe appeared before input"
        os.write(self.master, cli.PROBE.encode())  # No newline.
        assert self.echoed.wait(5), f"no post-attach input echo: {self.tail[-200:]!r}"
        return server


def validate_sessions(ids, clients, sessions, provider):
    expected = set(ids)
    assert ids and all(ids) and len(ids) == len(expected) == len(clients) == len(sessions), ids
    assert {c["session_id"] for c in clients} == expected, clients
    assert {s["session_id"] for s in sessions} == expected, sessions
    for s in sessions:
        assert (s["provider"], s["model"], s["working_dir"]) == (provider, pool.SONNET, str(WORK)), s
        assert s["status"] == "ready" and not s["is_processing"], s
        assert s["token_usage"]["input"] == s["token_usage"]["output"] == 0, s


def measure(roles):
    # The private /proc includes detached processes that PPID walks can miss.
    processes = {}
    for path in Path("/proc").glob("[0-9]*"):
        pid = int(path.name)
        if pid == 1:  # This Python process, including the account fixture.
            continue
        pss = cli.read_pss_mb(pid)
        if pss is None:
            if not path.exists() or "State:\tZ" in (path / "status").read_text():
                continue
            raise RuntimeError(f"cannot read smaps_rollup for live pid {pid}")
        processes[pid] = {"role": roles.get(pid, "other"), "pss_mib": pss}
    assert roles.keys() <= processes.keys(), (roles, processes)
    total = sum(p["pss_mib"] for p in processes.values() if p["role"] != "gateway")
    return {"total_mib": total, "processes": processes}


def prepare_client(binary):
    pool.isolate(binary)
    if not __debug__ or os.getpid() != 1:
        raise RuntimeError("requires assertions and a private PID namespace")
    WORK.mkdir()
    (pool.HOME / "config.toml").write_text("")
    # Independent inodes prevent unrelated users of the original (and the
    # excluded gateway) from taking a share of our executable's mapped pages.
    Path("/tmp/client").mkdir()
    client = shutil.copy("/tmp/jcode", "/tmp/client/jcode")
    with open(client, "rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    return client, digest


def start_fixture(handler):
    api = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    threading.Thread(target=api.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{api.server_port}"
    common = dict(PATH=os.defpath, LANG="C.UTF-8", TERM="xterm-256color", TMPDIR="/tmp/tasks",
                  JCODE_API_BASE=base + "/v1", JCODE_TEST_SESSION="1", JCODE_NO_TELEMETRY="1",
                  JCODE_MEMORY_ENABLED="0")
    env = dict(common, HOME="/tmp/home", JCODE_HOME=str(pool.HOME), JCODE_RUNTIME_DIR=str(pool.RUNTIME),
               JCODE_DEBUG_CONTROL="1", ANTHROPIC_API_KEY=pool.KEY)
    return base, common, env


def run_arm(binary, arm):
    client, digest = prepare_client(binary)
    base, common, env = start_fixture(Account)
    argv = [client, "--no-update", "--no-selfdev"]
    companion = start([*argv, "companion"], env)
    assert cli.wait_for_socket(str(pool.RUNTIME / "jcode-companion.sock"), 10), "no companion"
    roles = {companion.pid: "companion"}
    hosted = arm == "serverless"
    if hosted:
        gw, url = gateway(base, common)
        roles[gw.pid] = "gateway"
        env["JCODE_API_KEY"] = "fake-a"
        argv += ["--serverless", "--serverless-url", url]
    else:
        env.update(ANTHROPIC_BASE_URL=base, JCODE_TEMP_SERVER="1", JCODE_SERVER_OWNER_PID="1")
        daemon = start([*argv, "serve", "--socket", LOCAL_SOCKET], env)
        assert cli.wait_for_socket(LOCAL_SOCKET, 10), "no local daemon"
        argv += ["--socket", LOCAL_SOCKET]

    provider = "serverless" if hosted else "Claude"
    result = {"arm": arm, "sha256": digest, "provider": provider}
    terminals = []
    server = None
    for n in range(1, 11):
        term = Terminal([*argv, "--model", pool.SONNET], env)
        attached = term.probe()
        if server is None:
            server = attached
            assert server["scope"] == "temporary" and Path(term.socket).parent == pool.RUNTIME, server
            if hosted:
                assert server["owner_pid"] is None and Path(term.socket).name != "jcode.sock", server
                assert Account.account_seen.is_set() and Account.imported.is_set(), "no gateway import"
            else:
                assert server["pid"] == daemon.pid and term.socket == LOCAL_SOCKET, server
            result["socket"] = term.socket
            roles[server["pid"]] = "daemon"
        assert attached == server, "expected a single shared daemon"
        terminals.append(term)
        roles[term.proc.pid] = "tui"
        time.sleep(cli.DEFAULT_SETTLE_S)
        if n in (1, 10):
            sample = measure(roles)
            clients = pool.debug(server, "clients:map")["clients"]
            sessions = pool.debug(server, "sessions")
            validate_sessions([t.session for t in terminals], clients, sessions, provider)
            assert not Account.unexpected_post.is_set(), "unexpected request to account fixture"
            sample["ready_sessions"] = len(sessions)
            result[f"p{n}"] = sample
    result["marginal_mib"] = (result["p10"]["total_mib"] - result["p1"]["total_mib"]) / 9
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--repeats", type=int, default=3, help="fresh runs per arm (default: 3)")
    parser.add_argument("--_arm", choices=ARMS, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.repeats < 1:
        parser.error("--repeats must be positive")
    if args._arm:
        print(json.dumps(run_arm(args.binary, args._arm)))
        return

    runs = []
    for i in range(args.repeats):
        for arm in (ARMS if i % 2 == 0 else reversed(ARMS)):
            output = subprocess.check_output(
                [sys.executable, "-I", __file__, str(args.binary), "--_arm", arm],
                env={"PATH": os.defpath}, timeout=180)
            run = json.loads(output)
            if runs and run["sha256"] != runs[0]["sha256"]:
                raise RuntimeError("binary changed during benchmark")
            runs.append(run)
            print(f"{arm} {i+1}: P1={run['p1']['total_mib']:.2f} P10={run['p10']['total_mib']:.2f} "
                  f"(P10-P1)/9={run['marginal_mib']:.2f} MiB", file=sys.stderr)
    medians = {}
    for arm in ARMS:
        medians[arm] = statistics.median(r["marginal_mib"] for r in runs if r["arm"] == arm)
        print(f"{arm} median (P10-P1)/9: {medians[arm]:.2f} MiB", file=sys.stderr)
    method = {"pty": "80x24", "model": pool.SONNET, "turns": 0, "memory_enabled": False,
              "companion": "standalone", "settle_s": cli.DEFAULT_SETTLE_S, "gateway_in_total": False}
    print(json.dumps({"method": method, "runs": runs, "median_marginal_mib": medians}, indent=2))


if __name__ == "__main__":
    main()
