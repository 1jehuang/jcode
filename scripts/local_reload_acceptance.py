#!/usr/bin/env python3
"""Real Linux PTY /reload acceptance, without inference or the user's daemon.

Usage: python3 scripts/local_reload_acceptance.py --binary /path/to/jcode
The coordinator builds the binary separately. Requires unprivileged user/network
namespaces. All artifacts are retained, including raw PTY bytes and JSON evidence.
No environment credentials are inherited and network namespaces have no uplink.
"""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pty
import select
import signal
import struct
import subprocess
import tempfile
import termios
import time

from runtime_upgrade_acceptance import Wire, wait_until


def command_line(pid):
    return Path(f"/proc/{pid}/cmdline").read_bytes().decode().strip("\0").split("\0")


def stop(process):
    if process and process.poll() is None:
        os.killpg(process.pid, signal.SIGTERM)
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=5)


def run(binary, root):
    binary = binary.resolve(strict=True)
    subprocess.run(["unshare", "--user", "--map-root-user", "--net", "true"], check=True)
    for name in ("home", "data", "runtime", "tmp", "config", "cache", "state", "work", "install"):
        (root / name).mkdir(mode=0o700)
    data = root / "data"
    (data / "no_telemetry").touch()
    # An established-install hint prevents onboarding model validation pings
    # and lets the real composer receive /reload immediately.
    (data / "setup_hints.json").write_text(json.dumps({"launch_count": 10, "onboarding_start_choice_shown": True}))
    (data / "config.toml").write_text(
        '[features]\nserverless = true\n[display]\nauto_server_reload = false\n')
    initial = root / "initial-jcode"
    candidate = data / "builds/current/jcode"
    candidate.parent.mkdir(parents=True)
    # Reflink if supported. Never touch or execute the caller's installation.
    for destination in (initial, candidate):
        subprocess.run(["cp", "--reflink=auto", "--preserve=mode,timestamps", str(binary), str(destination)], check=True)
    stamp = binary.stat().st_mtime_ns
    os.utime(candidate, ns=(stamp, stamp))
    sock = root / "runtime/jcode.sock"
    env = {
        "PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", "TERM": "xterm-256color", "SHELL": "/bin/bash",
        "HOME": str(root / "home"), "JCODE_HOME": str(data), "TMPDIR": str(root / "tmp"),
        "JCODE_TEST_SESSION": "1", "JCODE_RUNTIME_DIR": str(root / "runtime"),
        "JCODE_SOCKET": str(sock), "XDG_RUNTIME_DIR": str(root / "runtime"),
        "XDG_CONFIG_HOME": str(root / "config"), "XDG_CACHE_HOME": str(root / "cache"),
        "XDG_STATE_HOME": str(root / "state"), "XDG_DATA_HOME": str(data),
        "JCODE_INSTALL_DIR": str(root / "install"), "JCODE_REPO_DIR": str(root / "work"),
        "JCODE_NO_AUTO_UPDATE": "1", "JCODE_MEMORY_ENABLED": "0", "JCODE_MEMORY_SIDECAR_ENABLED": "0",
        # Syntactically valid dummy credential only. No model message is sent.
        "ANTHROPIC_API_KEY": "sk-ant-local-reload-acceptance-not-a-real-key",
    }
    namespace = ["/usr/bin/unshare", "--user", "--map-root-user", "--net"]
    args = [str(initial), "--no-update", "--no-serverless", "--provider", "anthropic-api"]
    daemon = client = None
    master = slave = None
    evidence = {"binary": str(binary), "sha256": hashlib.file_digest(binary.open("rb"), "sha256").hexdigest(),
                "config_serverless": True, "inference_requested": False,
                "saved_account_pin": "not exercised: dummy API credential has no saved OAuth account"}
    transcript = bytearray()
    try:
        with (root / "daemon.log").open("wb") as log:
            daemon = subprocess.Popen(namespace + args + ["serve"], env=env, cwd=root / "work",
                                      stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
            def ping():
                wire = Wire(sock)
                try:
                    wire.send("ping", 1)
                    return wire.until("pong", 1)
                finally:
                    wire.close()
            wait_until(ping)
            wire = Wire(sock)
            try:
                wire.send("subscribe", 2, working_dir=str(root / "work"))
                wire.send("message", 3, content="local reload acceptance context only", no_reply=True)
                wire.until("context_message_added", 3)
                wire.send("get_history", 4)
                seeded = wire.until("history", 4)
                evidence["seed_session_id"] = seeded["session_id"]
            finally:
                wire.close()
            master, slave = pty.openpty()
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 140, 0, 0))
            def controlling_terminal():
                os.setsid()
                fcntl.ioctl(0, termios.TIOCSCTTY, 0)
            client = subprocess.Popen(namespace + args + ["--resume", seeded["session_id"]], env=env, cwd=root / "work", stdin=slave,
                                      stdout=slave, stderr=slave, preexec_fn=controlling_terminal)
            os.close(slave)
            slave = None
            def pump(seconds):
                end = time.monotonic() + seconds
                while time.monotonic() < end:
                    if select.select([master], [], [], min(.05, max(0, end-time.monotonic())))[0]:
                        try:
                            chunk = os.read(master, 65536)
                        except OSError:
                            break
                        transcript.extend(chunk)
                        # Respond to terminal device/cursor queries without sending user text.
                        if b"\x1b[6n" in chunk:
                            os.write(master, b"\x1b[1;1R")
            pump(5)
            assert client.poll() is None, "client exited before /reload"
            evidence["before_argv"] = command_line(client.pid)
            evidence["client_pid"] = client.pid
            evidence["client_net_namespace"] = os.readlink(f"/proc/{client.pid}/ns/net")
            assert evidence["client_net_namespace"] != os.readlink("/proc/self/ns/net")
            # Typing first suppresses automatic idle reload. Publish the newer
            # candidate and immediately submit the real slash command via PTY.
            for character in b"/reload":
                os.write(master, bytes([character]))
                pump(.08)
            pump(.2)
            assert b"Reload into" in transcript, "PTY slash picker did not receive /reload input"
            newer = max(time.time_ns(), stamp + 2_000_000_000)
            os.utime(candidate, ns=(newer, newer))
            os.write(master, b"\r")
            deadline = time.monotonic() + 25
            after = None
            while time.monotonic() < deadline:
                pump(.1)
                assert client.poll() is None, "client exited during reload"
                argv = command_line(client.pid)
                if os.path.samefile(f"/proc/{client.pid}/exe", candidate):
                    after = argv
                    break
            assert after, "real client re-exec onto isolated candidate was not observed"
            evidence["after_argv"] = after
            assert "--no-serverless" in after, f"local runtime flag lost across real reexec: {after}"
            assert "--serverless" not in after
            session_id = after[after.index("--resume") + 1]
            evidence["resumed_session_id"] = session_id
            assert session_id == seeded["session_id"], "reload changed the session identity"
            pump(4)
            assert client.poll() is None, "replacement client did not stay running"
            assert os.path.samefile(f"/proc/{client.pid}/exe", candidate), "client did not execute isolated candidate"
            assert "Reloading client with newer binary" in transcript.decode(errors="replace"), "did not observe /reload client command handler"
            wire = Wire(sock)
            try:
                wire.send("subscribe", 10, working_dir=str(root / "work"), target_session_id=session_id)
                wire.send("get_history", 11)
                history = wire.until("history", 11)
                assert history["session_id"] == session_id, "resumed session absent on private local daemon"
                assert history["messages"] == seeded["messages"], "reload changed persisted context"
                assert history.get("client_count", 0) >= 2, "replacement TUI did not reconnect to the local session"
                assert history["provider_name"] == seeded["provider_name"], "reload changed provider binding"
                assert history["provider_model"] == seeded["provider_model"], "reload changed model binding"
                evidence["history"] = history
            finally:
                wire.close()
            evidence["result"] = "passed"
    except BaseException as error:
        evidence["result"] = "failed"
        evidence["error"] = repr(error)
        raise
    finally:
        evidence["slash_reload_handler_seen"] = b"Reloading client with newer binary" in transcript
        evidence["client_exit_code_before_cleanup"] = client.poll() if client else None
        evidence["serverless_auth_error_seen"] = b"No Jcode account token found" in transcript
        stop(client)
        stop(daemon)
        for fd in (master, slave):
            if fd is not None:
                os.close(fd)
        (root / "pty.raw").write_bytes(transcript)
        (root / "acceptance.json").write_text(json.dumps(evidence, indent=2) + "\n")
    print(json.dumps({"result": "passed", "artifacts": str(root), "session": session_id}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--artifacts", type=Path)
    options = parser.parse_args()
    if options.artifacts:
        options.artifacts.mkdir(parents=True, exist_ok=False)
        root = options.artifacts.resolve()
    else:
        root = Path(tempfile.mkdtemp(prefix="local-reload-", dir=os.environ.get("JCODE_SCRATCH_DIR")))
    print(f"Artifacts: {root}", flush=True)
    run(options.binary, root)
