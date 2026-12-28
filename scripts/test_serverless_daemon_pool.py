#!/usr/bin/env python3
"""Offline regression: python3 scripts/test_serverless_daemon_pool.py PATH/TO/jcode [--wait-idle]

Requires Linux with user namespaces, unshare, mount and ip. No live-network
fallback. --wait-idle also waits for the 30-second reconnect grace for the
rejected, unsaved session and the daemons' 10-second idle monitor ticks.
"""

import argparse
import errno
import fcntl
import json
import os
import pty
import signal
import socket
import struct
import subprocess
import sys
import termios
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


HOME = Path("/tmp/config")
RUNTIME = Path("/tmp/run")
KEY = "sk-ant-offline-pool-fixture"
SONNET = "claude-sonnet-4-6"
OPUS = "claude-opus-4-6"


def isolate(binary):
    # The namespace init owns every descendant, even detached daemons. Exiting
    # tears down the processes and tmpfs on success, timeout or assertion failure.
    if not os.environ.get("_POOL_TEST_CHILD"):
        os.execvpe("unshare", [
            "unshare", "--map-root-user", "--net", "--mount-proc", "--pid",
            "--fork", "--kill-child", sys.executable, "-I", *sys.argv,
        ], {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "_POOL_TEST_CHILD": "1"})
    if os.getpid() != 1 or socket.if_nameindex() != [(1, "lo")]:
        raise RuntimeError("expected a fresh PID and network namespace")
    subprocess.run(["ip", "link", "set", "lo", "up"], check=True)
    # Hide even legacy hard-coded /tmp sockets. Preserve the supplied binary
    # through the mount, including when the build itself lives under /tmp.
    with binary.open("rb") as source:
        subprocess.run(["mount", "-t", "tmpfs", "tmpfs", "/tmp"], check=True)
        Path("/tmp/jcode").touch()
        subprocess.run(["mount", "--no-canonicalize", "--bind",
                        f"/proc/1/fd/{source.fileno()}", "/tmp/jcode"], check=True)
    os.chdir("/tmp")
    for directory in (HOME, RUNTIME, Path("home"), Path("tasks")):
        directory.mkdir(mode=0o700)
    (HOME / "setup_hints.json").write_text(json.dumps({
        "launch_count": 10, "onboarding_start_choice_shown": True,
    }))
    (HOME / "config.toml").write_text('''
[providers.team]
type = "openai-compatible"
base_url = "http://127.0.0.1:1/v1"
auth = "bearer"
api_key_env = "TEAM_CREDENTIAL"
default_model = "team-default"
''')


class Gateway(BaseHTTPRequestHandler):
    # Release both cold launches together, with different grants for the same tenant.
    ready = threading.Event()
    cold = threading.Barrier(2, action=ready.set, timeout=10)
    tenants = set()
    offline = threading.Event()
    turns = threading.Event()
    allow_health = threading.Event()
    allow_health.set()

    def log_message(self, *args):
        pass

    def reply(self, **payload):
        data = json.dumps(payload).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.offline.is_set():
            return self.send_error(503)
        if self.path != "/health":
            return self.send_error(404)
        if not self.allow_health.wait(timeout=6):
            return self.send_error(503)
        self.reply(capabilities=["account_routing.v1", "turn_context.v1", "turns.cancel.v1",
                                 "worker_inference.v1", "exact_route.v1", "turn_controls.v1"])

    def do_POST(self):
        if self.path.startswith("/v1/sessions/"):
            self.turns.set()
        if self.path != "/v1/auth/exchange":
            return self.send_error(404)
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        tenant = {"fake-a": "tenant-a", "fake-b": "tenant-b"}.get(body.get("account_token"))
        provider = body.get("provider")
        expected = {"anthropic": {"anthropic": KEY}, "worker": {}}.get(provider)
        if not tenant or expected is None or body.get("credentials") != expected:
            return self.send_error(403)
        if not self.ready.is_set():
            self.cold.wait()
        self.tenants.add(tenant)
        self.reply(tenant_id=tenant, provider=provider, expires_in=3600,
                   grant=f"{tenant}:{provider}:{int(time.time()) + 3600}.fake{self.client_address[1]}",
                   stored_providers=["anthropic"], imported_providers=len(expected))


def eventually(check, timeout=12):
    deadline = time.monotonic() + timeout
    while True:
        try:
            return check()
        except (AssertionError, FileNotFoundError, ConnectionRefusedError):
            if time.monotonic() >= deadline:
                raise
            time.sleep(0.04)


class Terminal:
    def __init__(self, url, workspace, model, account="fake-a", team_key=None):
        self.cwd = Path("/tmp") / workspace
        self.cwd.mkdir()
        self.model = model
        self.tail = b""
        env = dict(PATH="/usr/bin:/bin", TERM="xterm-256color", LANG="C.UTF-8",
                   HOME="/tmp/home", JCODE_HOME=str(HOME), TMPDIR="/tmp/tasks",
                   JCODE_RUNTIME_DIR=str(RUNTIME), JCODE_TEST_SESSION="1",
                   JCODE_NO_TELEMETRY="1", JCODE_MEMORY_ENABLED="0", JCODE_DEBUG_CONTROL="1",
                   JCODE_TEMP_SERVER_IDLE_SECS="1", JCODE_API_KEY=account, ANTHROPIC_API_KEY=KEY)
        args = []
        if team_key is not None:
            env["TEAM_CREDENTIAL"] = team_key
            args = ["--provider-profile", "team"]
        self.master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
        self.proc = subprocess.Popen([
            "/tmp/jcode", "--no-update", "--no-selfdev", "--serverless",
            "--serverless-url", url, "--model", model, *args,
        ], env=env, cwd=self.cwd, stdin=slave, stdout=slave, stderr=slave, start_new_session=True)
        os.close(slave)
        self.reader = threading.Thread(target=self.drain, daemon=True)
        self.reader.start()

    def drain(self):
        try:
            while data := os.read(self.master, 65536):
                self.tail = (self.tail + data)[-4096:]
        except OSError as exc:
            if exc.errno != errno.EIO:  # PTY closed
                raise
        finally:
            os.close(self.master)

    def attached(self):
        if self.proc.poll() is not None:
            raise RuntimeError(f"{self.cwd} exited {self.proc.returncode}: {self.tail!r}")
        pid = str(self.proc.pid)
        self.socket = (HOME / "client_sockets" / pid).read_text().strip()
        self.session = (HOME / "client_sessions" / pid).read_text().strip()
        metadata = Path(self.socket + ".server.json").resolve()
        if metadata.parent not in (RUNTIME, Path("/tmp")):
            raise RuntimeError(f"unexpected socket metadata path: {metadata}")
        return json.loads(metadata.read_text())

    def quit(self):
        os.write(self.master, b"/quit\r")
        status = self.proc.wait(timeout=8)
        assert status == 0, (status, self.tail)


def debug(server, command):
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(2)
        assert Path(server["debug_socket_path"]).resolve().parent == RUNTIME, server
        sock.connect(server["debug_socket_path"])
        pid, _, _ = struct.unpack("3i", sock.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        assert pid == server["pid"], (pid, server)
        sock.sendall((json.dumps({"type": "debug_command", "id": 1, "command": command}) + "\n").encode())
        with sock.makefile() as stream:
            for line in stream:
                event = json.loads(line)
                if event["type"] not in ("ack", "pong"):
                    assert event.get("ok"), event
                    return json.loads(event["output"])
    raise RuntimeError(f"no reply to {command}")


def check_clients(server, *terminals):
    def check():
        expected = {t.session: (str(t.cwd), t.model, "serverless") for t in terminals}
        clients = debug(server, "clients:map")["clients"]
        sessions = debug(server, "sessions")
        actual = {s["session_id"]: (s["working_dir"], s["model"], s["provider"]) for s in sessions}
        assert len(clients) == len(terminals) == len(expected), clients
        assert {c["session_id"] for c in clients} == set(expected), clients
        assert actual == expected, (actual, expected)
    eventually(check)


def check_idle(server):
    # After the launchers exit, PID 1 adopts their detached children.
    def exited():
        pid, status = os.waitpid(server["pid"], os.WNOHANG)
        assert pid, f"daemon {server['pid']} still running"
        return os.waitstatus_to_exitcode(status)

    # The rejected pin leaves an empty, unsaved session. The server retains
    # it for 30s before the first and second idle monitor ticks can run.
    code = eventually(exited, timeout=60)
    assert code == 44, code  # EXIT_IDLE_TIMEOUT
    path = server["socket_path"]
    sidecars = (path + ".server.json", path + ".hash", path + ".daemon.lock")
    for item in (path, server["debug_socket_path"], *sidecars):
        assert not Path(item).exists(), item


def check_recovery(server, a, b):
    # Both clients see the same failure and race to replace the relay. Kill
    # only the verified peer in this test's private PID namespace.
    assert os.getpid() == 1 and server["pid"] > 1
    original = a.session, b.session
    check_clients(server, a, b)
    os.kill(server["pid"], signal.SIGKILL)

    def replacement():
        new = a.attached()
        assert new["pid"] != server["pid"] and new == b.attached()
        return new

    new = eventually(replacement)
    assert new["socket_path"] == server["socket_path"] and new["owner_pid"] is None
    check_clients(new, a, b)
    assert original == (a.session, b.session)
    return new


def check_workers(url, hosted):
    first = Terminal(url, "worker-one", "team-one", team_key="fixture-one")
    second = Terminal(url, "worker-two", "team-two", team_key="fixture-one")
    third = Terminal(url, "worker-three", "team-one", team_key="fixture-two")
    worker = eventually(first.attached)
    assert worker == eventually(second.attached)
    separate = eventually(third.attached)
    assert len({s["pid"] for s in (hosted, worker, separate)}) == 3
    assert worker["owner_pid"] is None and separate["owner_pid"] is None
    worker = check_recovery(worker, first, second)
    check_clients(separate, third)
    first.quit()
    second.quit()
    third.quit()
    return worker, separate


def check_rejected_model(url):
    # Hold the gateway handshake so Enter queues a real prompt before the
    # session's provider has had a chance to reject --model.
    Gateway.allow_health.clear()
    invalid = Terminal(url, "invalid", "unsupported-route:bad")

    def ready():
        assert invalid.tail and not termios.tcgetattr(invalid.master)[3] & termios.ICANON

    def queued():
        assert b"Queued for send after reconnect" in invalid.tail, invalid.tail

    try:
        eventually(ready, timeout=3)
        os.write(invalid.master, b"\x1b[200~offline fixture\x1b[201~\r")
        eventually(queued, timeout=2)
    finally:
        Gateway.allow_health.set()
    assert invalid.proc.wait(timeout=8) != 0, invalid.tail
    invalid.reader.join(timeout=1)
    assert b"unsupported-route" in invalid.tail, invalid.tail


def exercise(url, wait_idle):
    a = Terminal(url, "alpha", SONNET)
    b = Terminal(url, "beta", OPUS)
    shared = eventually(a.attached)
    sibling = eventually(b.attached)
    assert shared == sibling, (shared, sibling)
    assert Gateway.ready.is_set()
    assert Path(a.socket).parent == RUNTIME and Path(a.socket).name != "jcode.sock", a.socket
    shared = check_recovery(shared, a, b)

    # Close whichever terminal actually won the replacement race.
    if shared["ppid"] == b.proc.pid:
        a, b = b, a
    a.quit()
    check_clients(shared, b)

    other = Terminal(url, "other", b.model, account="fake-b")
    separate = eventually(other.attached)
    assert Gateway.tenants == {"tenant-a", "tenant-b"}, Gateway.tenants
    assert separate["pid"] != shared["pid"] and other.socket != b.socket, separate
    for server in (shared, separate):
        assert server["scope"] == "temporary" and server["owner_pid"] is None, server
        assert server["idle_timeout_secs"] == 1, server
    check_clients(separate, other)
    check_clients(shared, b)

    b.quit()
    check_clients(shared)
    warm = Terminal(url, "warm", a.model)
    assert eventually(warm.attached) == shared, warm.socket
    check_clients(shared, warm)
    check_clients(separate, other)
    check_rejected_model(url)
    check_clients(shared, warm)
    workers = check_workers(url, shared)
    assert not Gateway.turns.is_set()
    print("PASS: rejected invalid model, independent worker models, distinct profile credentials")
    # A failed exchange, even for the same account, must not reach the live
    # relay or publish a local provider at its shared address.
    Gateway.offline.set()
    local = Terminal(url, "offline", SONNET)
    fallback = eventually(local.attached)
    assert fallback["owner_pid"] == local.proc.pid and local.socket != warm.socket, fallback
    assert fallback["pid"] not in (shared["pid"], separate["pid"])
    check_clients(shared, warm)
    local.quit()
    warm.quit()
    other.quit()
    print(f"PASS: shared PID {shared['pid']}, distinct routes, crash recovery, sibling exit, warm reconnect, isolated PID {separate['pid']}, private fallback")
    if wait_idle:
        for server in (shared, separate, fallback, *workers):
            check_idle(server)
        print("PASS: daemons exited idle and removed their sockets and sidecars")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--wait-idle", action="store_true")
    args = parser.parse_args()
    isolate(args.binary)
    with ThreadingHTTPServer(("127.0.0.1", 0), Gateway) as gateway:
        threading.Thread(target=gateway.serve_forever, daemon=True).start()
        exercise(f"http://127.0.0.1:{gateway.server_port}", args.wait_idle)
