#!/usr/bin/env python3
"""Accept a hot reload of a busy server against a real binary, never the live daemon.

Usage: python3 scripts/hot_reload_acceptance.py --binary target/selfdev/jcode
Requires Linux unshare user/network namespaces. The daemon has private HOME,
JCODE_HOME, runtime and task directories, and no credentials or network, so
its one prompt is saved but never answered. One background Bash command,
stopped in the middle of a line, must run across two `server reload --force`
handoffs and then finish with its own exit code, complete output and no zombie.
Its completion must reach the session when a terminal reattaches.
"""
import argparse
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time

from runtime_upgrade_acceptance import Wire, wait_until


def run(binary, root):
    for name in ("home", "data", "runtime", "tmp", "config", "cache", "state", "work", "install"):
        (root / name).mkdir(mode=0o700, parents=True)
    (root / "data/no_telemetry").touch()
    sock = root / "runtime/jcode.sock"
    env = {
        "PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", "SHELL": "/bin/bash", "HOME": str(root / "home"),
        "JCODE_HOME": str(root / "data"), "TMPDIR": str(root / "tmp"),
        "JCODE_RUNTIME_DIR": str(root / "runtime"), "JCODE_SOCKET": str(sock),
        "XDG_RUNTIME_DIR": str(root / "runtime"), "XDG_CONFIG_HOME": str(root / "config"),
        "XDG_CACHE_HOME": str(root / "cache"), "XDG_STATE_HOME": str(root / "state"),
        "XDG_DATA_HOME": str(root / "data"), "JCODE_INSTALL_DIR": str(root / "install"),
        "JCODE_NO_AUTO_UPDATE": "1", "JCODE_DEBUG_CONTROL": "1", "JCODE_NON_INTERACTIVE": "1",
        "JCODE_MEMORY_ENABLED": "0", "JCODE_MEMORY_SIDECAR_ENABLED": "0",
        "ANTHROPIC_API_KEY": "sk-ant-hot-reload-acceptance-not-a-real-key",
    }
    cli = [str(binary), "--no-update", "--no-serverless", "--provider", "anthropic-api"]
    log = (root / "daemon.log").open("wb")
    daemon = subprocess.Popen(
        ["/usr/bin/unshare", "--user", "--map-root-user", "--net", *cli, "serve"],
        env=env, cwd=root / "work", stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
    tasks = root / "tmp/jcode-bg-tasks"
    evidence = {"binary": str(binary)}

    def ping():
        wire = Wire(sock)
        try:
            wire.send("ping", 1)
            return wire.until("pong", 1)
        finally:
            wire.close()

    def cmd(*args):
        done = subprocess.run([str(binary), "--no-update", *args], env=env, cwd=root / "work",
                              capture_output=True, text=True, timeout=60)
        assert done.returncode == 0, (args, done.stdout, done.stderr)
        return done.stdout

    def image():
        # exec keeps the PID, so only the log can count process images.
        return sum(p.read_text(errors="replace").count("Published reload socket-ready")
                   for p in (root / "data/logs").glob("*.log"))

    def start(command, **options):
        call = {"command": command, "run_in_background": True, **options}
        before = set(tasks.glob("*.status.json"))
        cmd("debug", "-S", session, "tool:bash " + json.dumps(call))
        return wait_until(lambda: next(iter(set(tasks.glob("*.status.json")) - before), None))

    def status(path):
        return json.loads(path.read_text())

    def output(path):
        return Path(str(path).replace(".status.json", ".output")).read_text()

    def reload():
        count, begin = image(), time.monotonic()
        cmd("server", "reload", "--force")
        wait_until(lambda: image() > count and ping())
        return round(time.monotonic() - begin, 2)

    try:
        wait_until(ping)
        wire = Wire(sock)
        wire.send("subscribe", 2, working_dir=str(root / "work"))
        wire.send("get_history", 3)
        session = wire.until("history", 3)["session_id"]
        # Only a session with a saved prompt can be reattached. The turn itself
        # cannot succeed without a network, so stop it once the prompt is saved.
        wire.send("message", 5, content="Saved prompt")
        saved = root / f"data/sessions/{session}.json"
        wait_until(lambda: saved.exists() and any(
            "Saved prompt" in p.read_text() for p in saved.parent.glob(f"{session}*")))
        wire.send("cancel", 6)
        go = root / "work/go"
        long = start(f"echo first; printf 'half '; until [ -e {go} ]; do sleep .05; done; echo line; exit 5")
        wait_until(lambda: "first" in output(long))
        pid = daemon.pid
        evidence["reload_seconds"] = [reload(), reload()]
        logs = "".join(p.read_text(errors="replace") for p in (root / "data/logs").glob("*.log"))
        assert logs.count("Server: exec'ing into") == 2, "the process image was not replaced"
        assert daemon.poll() is None and daemon.pid == pid
        time.sleep(1.5)
        assert status(long)["status"] == "running", status(long)
        go.touch()
        wait_until(lambda: status(long)["status"] != "running")
        final, text = status(long), output(long)
        assert final["exit_code"] == 5, final
        assert text.count("first") == 1 and text.count("half line") == 1, text
        evidence["output"] = text
        wire.close()
        # The session had no window when the command ended, so the completion was
        # kept. A terminal that still holds its transcript only sends Subscribe.
        kept = tasks / "reload-pending-completions.json"
        assert wait_until(lambda: kept.exists() and long.name.split(".")[0] in kept.read_text())
        wire = Wire(sock)
        wire.send("subscribe", 4, working_dir=str(root / "work"), target_session_id=session,
                  client_has_local_history=True)
        wait_until(lambda: not kept.exists() or long.name.split(".")[0] not in kept.read_text())
        evidence["kept_completion_delivered"] = True
        wire.close()
        children = subprocess.run(["ps", "-o", "stat=,args=", "--ppid", str(pid)],
                                  capture_output=True, text=True).stdout
        assert not [line for line in children.splitlines() if line.startswith("Z")], children
        evidence["result"] = "passed"
    except BaseException as error:
        evidence.update(result="failed", error=repr(error))
        raise
    finally:
        if daemon.poll() is None:
            os.killpg(daemon.pid, signal.SIGTERM)
            try:
                daemon.wait(timeout=5)
            except subprocess.TimeoutExpired:
                os.killpg(daemon.pid, signal.SIGKILL)
        (root / "acceptance.json").write_text(json.dumps(evidence, indent=2) + "\n")
        print(json.dumps(evidence))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    options = parser.parse_args()
    root = Path(tempfile.mkdtemp(prefix="hot-reload-", dir=os.environ.get("JCODE_SCRATCH_DIR")))
    print(f"Artifacts: {root}", flush=True)
    run(options.binary.resolve(strict=True), root)
