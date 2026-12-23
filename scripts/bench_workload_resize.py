"""Optional live resize trial for bench_workload_pss (Linux, isolated PID 1)."""

import hashlib
import json
import os
import signal
import statistics
import termios
import time

import bench_session_pss as bench


SIZES = ((160, 50), (133, 42), (102, 32), (80, 24))  # columns, rows


def long_answer():
    return "\n".join(
        f"{i}. A long but synthetic multi-paragraph answer for a real terminal "
        "with **bold** words, plain text, symbols 🦀 and code `fn main()`."
        for i in range(850)
    )


def measure(roles, sessions, command, reply):
    """Sample before diagnostics, then verify attachment, scrolling and the retained draft."""
    def write(data):
        for term in sessions.values():
            if os.write(term.master, data) != len(data):
                raise RuntimeError("short PTY write")

    def capture(size):
        result = bench.measure(roles)
        for term in sessions.values():
            assert term.proc.poll() is None and roles[term.proc.pid] == "tui"
            assert not termios.tcgetattr(term.master)[3] & (termios.ECHO | termios.ICANON)
            assert tuple(termios.tcgetwinsize(term.master)) == size[::-1]
        return result | {"size": size}

    initial = capture(SIZES[0])
    snapshots = []
    draft = ""
    for step, size in enumerate(SIZES[1:], 1):
        for term in sessions.values():
            term.size = size
            termios.tcsetwinsize(term.master, size[::-1])
            os.kill(term.proc.pid, signal.SIGWINCH)
        time.sleep(0.7)
        write(b"\x1b[5~")  # Page Up and back down, before appending each fragment.
        time.sleep(0.25)
        write(b"\x1b[6~")
        time.sleep(0.22)
        token = f"vf{step}kx"
        draft += token
        for term in sessions.values():
            term.echo_token = token
            term.echoed.clear()
        write(token.encode())
        assert all(term.echoed.wait(6) for term in sessions.values()), "missing echo after resize"
        time.sleep(1)
        snapshots.append(capture(size))

    def offsets(scrolled, expected=draft):
        values = []
        for sid in sessions:
            state = json.loads(command("client:state", sid))
            assert state["remote_session_id"] == sid and not state["processing"]
            assert state["input"] == expected and state["cursor_pos"] == len(expected)
            values.append(state["scroll_offset"])
        assert all(v > 0 if scrolled else v == 0 for v in values), values
        return values

    for sid in sessions:
        assert tuple(json.loads(command("client:layout", sid))["terminal_size"]) == SIZES[-1]
    before = offsets(False)
    write(b"\x1b[5~")
    up = bench.pool.eventually(lambda: offsets(True))
    write(b"\x1b[6~")
    down = bench.pool.eventually(lambda: offsets(False))
    write(b"\x15")  # Ctrl-U, don't submit a sixth prompt.
    bench.pool.eventually(lambda: offsets(False, ""))
    answer = reply.encode()
    return initial | dict(resize=snapshots, retained_draft=draft, scroll_offsets=[before, up, down],
                          answer_bytes=len(answer), answer_sha256=hashlib.sha256(answer).hexdigest())


def medians(runs):
    """Subtract within a repetition, not across independently sorted columns."""
    samples = {f"{w}x{h}": [] for w, h in SIZES}
    for run in runs:
        one, ten = ([r, *r["resize"]] for r in (run["p1"], run["p10"]))
        for size, a, b in zip(SIZES, one, ten, strict=True):
            assert tuple(a["size"]) == tuple(b["size"]) == size
            samples[f"{size[0]}x{size[1]}"].append((b["total_mib"] - a["total_mib"]) / 9)
    return {k: statistics.median(v) for k, v in samples.items()}
