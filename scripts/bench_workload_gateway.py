"""Loopback account and gateway fixtures for bench_workload_pss, never for real credentials."""
import hashlib
import http.client
import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path

import bench_session_pss as bench


class Vault(bench.Account):
    snapshot = None

    def do_GET(self):
        if self.path == "/v1/vault/routing":
            assert self.snapshot
            return self.reply(routing_revision=1, routing=self.snapshot)
        if self.path == "/v1/vault/credential":
            assert self.snapshot and self.headers["x-jcode-provider"] == "anthropic"
            return self.reply(secret=bench.pool.KEY, routing_revision=1)
        super().do_GET()

    def do_POST(self):
        if self.path == "/v1/agents/status":
            # The signed-in terminal reports session inventory changes.
            assert isinstance(json.loads(self.rfile.read(int(self.headers["Content-Length"]))), dict)
            return self.reply(devices=0)
        if self.path == "/v1/vault/import":
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert body["credentials"] == {"anthropic": bench.pool.KEY}
            routing = body["routing"]
            route, = routing["routes"]
            assert route["slot"] == route["provider"] == "anthropic"
            assert self.snapshot is None or self.snapshot == routing
            Vault.snapshot = routing
            self.imported.set()
            return self.reply(imported=1, providers=["anthropic"], routing_revision=1)
        super().do_POST()


def headless_env(env, url):
    """Obtain a real grant from the private gateway for the single 'serve' process."""
    route = dict(slot="anthropic", account_key="anthropic-api", provider="anthropic",
                 priority=2, auto_switch=False)
    payload = dict(account_token=env["JCODE_API_KEY"], provider="anthropic",
                   credentials={"anthropic": bench.pool.KEY},
                   routing=dict(version=1, failover_enabled=True, routes=[route]))
    conn = http.client.HTTPConnection(*bench.GATEWAY, timeout=10)
    try:
        conn.request("POST", "/v1/auth/exchange", json.dumps(payload), {"Content-Type": "application/json"})
        response = conn.getresponse()
        assert response.status == 200, response.status
        grant = json.load(response)
    finally:
        conn.close()
    assert grant["provider"] == "anthropic" and grant["stored_providers"] == ["anthropic"]
    env.update(JCODE_SERVERLESS_RUNTIME="serverless", JCODE_SERVERLESS_URL=url,
               JCODE_SERVERLESS_GRANT=grant["grant"], JCODE_SERVERLESS_PROVIDER=grant["provider"],
               JCODE_SERVERLESS_TENANT=grant["tenant_id"], JCODE_SERVERLESS_STORED_PROVIDERS="anthropic",
               JCODE_SERVERLESS_VAULT_KEYS=route["account_key"])


def start(source, client_digest, model_handler):
    # bench.prepare_client must already have isolated the entire run. The
    # test-only gateway has a fixed model endpoint, never a production override.
    assert os.getpid() == 1 and socket.if_nameindex() == [(1, "lo")]
    root = Path("/tmp/gateway")
    root.mkdir()
    (root / "tasks").mkdir()
    binary = root / "jcode"
    with binary.open("xb") as out:
        shutil.copyfileobj(source, out)
    binary.chmod(0o700)
    with binary.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if digest == client_digest:
        raise ValueError("the fixture gateway must be a distinct, test-only build")

    class ModelServer(ThreadingHTTPServer):
        request_queue_size = 64

    model = ModelServer(("127.0.0.1", 8124), model_handler)
    threading.Thread(target=model.serve_forever, daemon=True).start()
    base, common, env = bench.start_fixture(Vault)
    env["JCODE_API_KEY"] = "fake-a"
    gateway_env = dict(common, HOME=str(root), TMPDIR=str(root / "tasks"),
                       JCODE_HOME=str(root / ".jcode"), JCODE_RUNTIME_DIR=str(root / "run"),
                       JCODE_ADMIN_TOKEN=secrets.token_hex(18), JCODE_PROXY_SIGNING_KEY=secrets.token_hex(32))
    address = f"{bench.GATEWAY[0]}:{bench.GATEWAY[1]}"
    # Hide the workspace only from the gateway. It must use client-side tools.
    # exec keeps the excluded PID identical to that of the verified executable.
    isolate = """
import os, subprocess, sys
subprocess.run(['mount', '-t', 'tmpfs', 'tmpfs', '/tmp/work'], check=True)
assert not os.listdir('/tmp/work')
os.execv(sys.argv[1], sys.argv[1:])
"""
    proc = subprocess.Popen(["unshare", "--mount", sys.executable, "-I", "-c", isolate,
                             binary, "server", "serverless-gateway", "--bind", address,
                             "--storage-root", str(root / "store"), "--auth-proxy", base],
                            cwd=root, env=gateway_env, start_new_session=True, stdin=subprocess.DEVNULL,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    bench.pool.eventually(lambda: socket.create_connection(bench.GATEWAY, timeout=1)).close()
    assert os.path.samefile(f"/proc/{proc.pid}/exe", binary)
    assert os.stat(f"/proc/{proc.pid}/root/tmp/work").st_dev != bench.WORK.stat().st_dev
    return env, proc, f"http://{address}", digest
