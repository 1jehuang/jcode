#!/usr/bin/env python3
"""Offline host acceptance: isolated Firefox + simulated paired phone. No real vault.

Run as a normal user after justrust build --locked --release. Requires unprivileged
Linux user/network namespaces, bubblewrap, certutil, zbarimg, Pillow and
cryptography. The test cannot run against an existing service or browser.
"""

import hashlib
import io
import os
import pty
import select
import socket
import ssl
import struct
import subprocess as sp
import sys
import tempfile
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import ClassVar

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from PIL import Image

ROOT = Path(__file__).resolve().parents[1]
HOST = "10.9.0.1"
PORT = 27483
ADDR = f"{HOST}:{PORT}"
DOMAIN = b"Jcode Private Firefox v1\0"
STATE = "/var/lib/jcode-private-firefox"
FIREFOX = "/jcode-private-firefox"


class Page(BaseHTTPRequestHandler):
    mode = "stay"
    events: ClassVar[list[str]] = []

    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.headers.get("Host") == "www.homedepot.com" and self.path.startswith("/s/"):
            Page.events.append(self.path)
        self.send_response(200)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.end_headers()
        if self.path == "/state":
            self.wfile.write(Page.mode.encode())
        elif self.path.startswith("/event/"):
            Page.events.append(self.path[7:])
        elif self.path == "/plain":
            # No script, key handler or named fields. The marker depends on the
            # actual values. A submit sends only an empty fixture request.
            self.wfile.write(b"""<!doctype html><title>Offline form</title>
<style>
button{position:fixed;left:300px;top:300px;width:230px;height:260px;
       background:#ddd;border:0;color:transparent}
#identity:valid ~ #card:invalid ~ button{background:#1166fa}
#identity:valid ~ #card:valid ~ button{background:#fa11de}
</style>
<form action="/event/manual-submit" autocomplete="off">
<input id="identity" placeholder="Dummy address" required pattern="Fixture Street">
<input id="card" placeholder="Dummy card" required pattern="NOT-A-CARD">
<button aria-label="Submit offline fixture"></button></form>""")
        else:
            self.wfile.write(b"""<!doctype html><title>Test only</title>
<style>body{background:#fff; height:2000px}input{position:absolute;left:50px;top:190px;width:240px;height:60px;background:#00ff00}</style>
<form><input autocomplete="cc-number" placeholder="Fixture only"></form>
<script>
const field = document.querySelector('input');
function report(name) { fetch('/event/'+name); }
field.addEventListener('input',()=>{if(field.value==='demo-input')report('typed')});
window.addEventListener('submit',e=>{e.preventDefault(); report('submitted')});
window.addEventListener('scroll',()=>report('scrolled'),{once:true});
window.addEventListener('keydown',e=>{
  if(e.ctrlKey && e.shiftKey && e.code==='Digit8'){
    e.preventDefault(); report('identity');
  }
  if(e.ctrlKey && e.shiftKey && e.code==='Digit7'){
    e.preventDefault(); report('shortcut'); field.value='demo-only';
    document.body.style.background='#77aaff';
  }
});
let previous='stay';
setInterval(async()=>{
 const mode=await (await fetch('/state')).text(); if (mode===previous) return;
 previous=mode;
 if(mode==='change'){document.body.style.background='orange'; report('changed');}
 if(mode==='navigate'){history.pushState({}, '', '/other'); report('navigated');}
 if(mode==='replace'){history.replaceState({}, '', '/next'); report('replaced');}
},120);
report('ready');
</script>""")


@contextmanager
def site(tmp, profile):
    crt, key = tmp / "test.crt", tmp / "test.key"
    # A CA and a separate server leaf, installed only in the disposable NSS DB.
    ca = tmp / "ca.crt"
    sp.run(
        [
            "openssl",
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=Fixture Root",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign,cRLSign",
            "-keyout",
            tmp / "ca.key",
            "-out",
            ca,
        ],
        check=True,
        capture_output=True,
    )
    sp.run(
        [
            "openssl",
            "req",
            "-new",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-subj",
            "/CN=pay.example",
            "-keyout",
            key,
            "-out",
            tmp / "leaf.csr",
        ],
        check=True,
        capture_output=True,
    )
    (tmp / "extensions").write_text("""basicConstraints=CA:FALSE
subjectAltName=DNS:pay.example,DNS:other.example,DNS:profile.example,DNS:www.homedepot.com
extendedKeyUsage=serverAuth
""")
    sp.run(
        [
            "openssl",
            "x509",
            "-req",
            "-days",
            "1",
            "-in",
            tmp / "leaf.csr",
            "-CA",
            ca,
            "-CAkey",
            tmp / "ca.key",
            "-CAcreateserial",
            "-extfile",
            tmp / "extensions",
            "-out",
            crt,
        ],
        check=True,
        capture_output=True,
    )
    db = f"sql:{profile}"
    sp.run(["certutil", "-N", "-d", db, "--empty-password"], check=True)
    sp.run(
        ["certutil", "-A", "-d", db, "-t", "C,,", "-n", "fixture", "-i", ca],
        check=True,
    )
    with ThreadingHTTPServer(("127.0.0.1", 443), Page) as server:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(crt, key)
        server.socket = context.wrap_socket(server.socket, server_side=True)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            yield
        finally:
            server.shutdown()


def jail(tmp):
    (tmp / "passwd").write_text(
        f"root:x:0:0::/root:/bin/sh\njcode-private:x:1555:1555::{STATE}:/bin/false\n"
    )
    (tmp / "hosts").write_text(
        "127.0.0.1 localhost pay.example other.example profile.example bad.example www.homedepot.com\n"
    )
    return [
        "bwrap",
        "--unshare-user",
        "--uid",
        "1555",
        "--gid",
        "1555",
        "--unshare-pid",
        "--unshare-uts",
        "--unshare-ipc",
        "--die-with-parent",
        "--ro-bind",
        "/usr",
        "/usr",
        "--symlink",
        "usr/lib",
        "/lib",
        "--symlink",
        "usr/bin",
        "/bin",
        "--symlink",
        "usr/lib",
        "/lib64",
        "--ro-bind",
        "/etc",
        "/etc",
        "--ro-bind",
        tmp / "passwd",
        "/etc/passwd",
        "--ro-bind",
        tmp / "hosts",
        "/etc/hosts",
        "--bind",
        tmp / "state",
        STATE,
        "--ro-bind",
        ROOT / "target/release/jcode-private-firefox",
        FIREFOX,
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--tmpfs",
        "/tmp",
        "--tmpfs",
        "/run",
        "--clearenv",
        "--setenv",
        "PATH",
        "/usr/bin:/bin",
        "--setenv",
        "LANG",
        "C.UTF-8",
        FIREFOX,
    ]


def qr(master):
    # Decode the real console QR without printing the ticket or saving an image.
    output = b""
    while b"\x1b[0m" not in output:
        assert select.select([master], [], [], 8)[0], "no enrollment QR"
        output += os.read(master, 8192)
    lines = output.split(b"\x1b[30;47m")[1].split(b"\x1b[0m")[0].decode().splitlines()
    pixels = Image.new("L", (len(lines[0]), 2 * len(lines)), 255)
    for y, line in enumerate(lines):
        for x, ch in enumerate(line):
            if ch in "▀█":
                pixels.putpixel((x, 2 * y), 0)
            if ch in "▄█":
                pixels.putpixel((x, 2 * y + 1), 0)
    data = io.BytesIO()
    pixels.resize((pixels.width * 6, pixels.height * 6), Image.Resampling.NEAREST).save(
        data, "PNG"
    )
    code = (
        sp.run(
            ["zbarimg", "--nodbus", "-q", "--raw", "-"],
            input=data.getvalue(),
            capture_output=True,
            check=True,
        )
        .stdout.decode()
        .strip()
    )
    prefix, ip, port, pin, ticket = code.split(":")
    assert (prefix, ip, int(port)) == ("jpf1", HOST, PORT)
    return pin, bytes.fromhex(ticket)


def connect(pin):
    end = time.monotonic() + 10
    while True:
        try:
            sock = socket.create_connection((HOST, PORT), timeout=15)
            break
        except ConnectionRefusedError:
            if time.monotonic() >= end:
                raise
            time.sleep(0.1)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    # Fixture pin is the only trust root. No application data before this check.
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    conn = ctx.wrap_socket(sock)
    assert hashlib.sha256(conn.getpeercert(binary_form=True)).hexdigest() == pin
    return conn


def send(s, data):
    s.sendall(struct.pack(">I", len(data)) + data)


def read(s, count):
    data = b""
    while len(data) < count:
        chunk = s.recv(count - len(data))
        if not chunk:
            raise EOFError
        data += chunk
    return data


def packet(s):
    (count,) = struct.unpack(">I", read(s, 4))
    assert 0 < count <= 2 * 1024 * 1024
    return read(s, count)


def closed(s):
    try:
        data = s.recv(1)
    except (ssl.SSLEOFError, ConnectionResetError):
        return
    assert data == b"", "expected disconnect"


def proof(key, challenge, extra=b""):
    return (
        challenge[:1]
        + extra
        + key.sign(DOMAIN + challenge + extra, ec.ECDSA(hashes.SHA256()))
    )


def enroll(cmd, key):
    master, slave = pty.openpty()
    with sp.Popen(cmd + ["pair", ADDR], stdin=slave, stdout=slave) as p:
        os.close(slave)
        try:
            pin, ticket = qr(master)
            public = key.public_key().public_bytes(
                serialization.Encoding.X962,
                serialization.PublicFormat.UncompressedPoint,
            )
            with connect(pin) as conn:
                challenge = packet(conn)
                assert len(challenge) == 33 and challenge.startswith(b"P")
                send(conn, proof(key, challenge, bytes(32) + public))
                closed(conn)
            with connect(pin) as conn:
                send(conn, proof(key, packet(conn), ticket + public))
                assert packet(conn) == b"K"
            assert p.wait(timeout=4) == 0
            return pin
        finally:
            os.close(master)
            if p.poll() is None:
                p.terminate()


class Phone:
    def __init__(self, conn, key):
        self.conn, self.key, self.seq = conn, key, 0
        challenge = packet(conn)
        assert len(challenge) == 33 and challenge[:1] == b"S"
        self.login = proof(key, challenge)
        send(conn, self.login)
        assert packet(conn) == b"K"

    def frame(self, command=b"F", args=b"", status=0, seq=None):
        if command:
            frame = (
                b""
                if command in (b"F", b"Q")
                else struct.pack(">I", self.seq if seq is None else seq)
            )
            send(self.conn, command + frame + args)
        data = packet(self.conn)
        kind, seq, actual, flags, size = struct.unpack(">cIBBB", data[:8])
        expected = (status,) if isinstance(status, int) else status
        assert (kind, seq) == (b"J", self.seq + 1) and actual in expected, (
            kind,
            seq,
            actual,
            status,
        )
        self.seq, self.flags = seq, flags
        self.host = data[8 : 8 + size].decode()
        self.image = data[8 + size :]
        assert Image.open(io.BytesIO(self.image)).size == (800, 1040)
        return actual

    def stable(self, host, flags=None):
        end = time.monotonic() + 12
        previous = None
        unchanged = 0
        while time.monotonic() < end:
            status = self.frame(status=(0, 1))
            unchanged = (
                unchanged + 1
                if status == 0
                and self.host == host
                and self.image == previous
                and flags in (None, self.flags)
                else 0
            )
            if unchanged >= 4:
                return
            previous = self.image
            time.sleep(0.12)
        raise AssertionError(("missing stable document", self.host, self.flags))

    def challenge(self, *, setup=False, identity=False):
        if setup:
            assert not self.host and self.flags & (16 if identity else 4)
            kind, target = (b"A" if identity else b"B"), b"about:addons"
        else:
            assert self.host == "pay.example" and self.flags & (8 if identity else 2)
            kind, target = (b"D" if identity else b"C"), b"pay.example"
        send(self.conn, kind + struct.pack(">I", self.seq))
        challenge = packet(self.conn)
        assert challenge[0:1] == kind, ("challenge refused", challenge[5:7])
        assert challenge[33:] == struct.pack(">I", self.seq) + target
        return challenge


def wait_event(event):
    end = time.monotonic() + 6
    while event not in Page.events and time.monotonic() < end:
        time.sleep(0.1)
    assert event in Page.events, ("missing fixture event", event)


def browser_running():
    # Only the PID namespace created below is visible in this /proc.
    for path in Path("/proc").glob("[0-9]*/comm"):
        try:
            if path.read_text().strip().lower() in ("firefox", "firefox-bin"):
                return True
        except (FileNotFoundError, ProcessLookupError):
            continue
    return False


def wait_browser_closed():
    end = time.monotonic() + 6
    while browser_running() and time.monotonic() < end:
        time.sleep(0.05)
    assert not browser_running(), "Firefox survived the lease"


def test_setup(key, pin):
    # No command before a frame except N/0, H/0, L/0, F or Q, and no launch on authentication alone.
    with connect(pin) as conn:
        Phone(conn, key)
        assert not browser_running()
        send(conn, b"K" + bytes(4) + b"\x02")
        closed(conn)
    with connect(pin) as conn:
        phone = Phone(conn, key)
        phone.frame()  # Legacy F still starts a blank session.
        phone.stable("", flags=0)
        assert browser_running()
        phone.frame(b"B", status=2)
        phone.frame(b"A", status=2)
        phone.frame(b"D", status=2)
        phone.frame(b"V", status=2)
        # Opening the manager is insufficient: no shortcut entry has focus.
        phone.frame(b"K", b"\x06")
        phone.stable("")
        phone.frame(b"I", b"about:addons")
        phone.stable("")
        phone.frame(b"K", b"\x02")
        phone.stable("", flags=0)
        phone.frame(b"C", status=2)
        phone.frame(b"B", status=2)
        phone.frame(b"A", status=2)
        phone.frame(b"D", status=2)
        phone.frame(b"V", status=2)
        assert not Page.events
        # No X packet: dropping the transport itself must terminate Firefox.
    wait_browser_closed()


def test_session(key, pin):
    with connect(pin) as conn:
        send(conn, proof(ec.generate_private_key(ec.SECP256R1()), packet(conn)))
        closed(conn)
    with connect(pin) as conn:
        phone = Phone(conn, key)
        with connect(pin) as other:
            send(other, proof(key, packet(other)))
            closed(other)
        assert not Page.events
        phone.frame(b"N", b"pay.example")
        wait_event("ready")
        phone.stable("pay.example")
        assert phone.flags == 3
        phone.frame(b"D", status=2)  # Legacy N cannot opt into identity mid-session.
        phone.frame(b"B", status=2)
        phone.frame(b"K", b"\x02", seq=0, status=1)
        req = phone.challenge()
        send(conn, phone.login)
        closed(conn)
    with connect(pin) as conn:
        challenge = packet(conn)
        assert challenge[0:1] == b"S"
        send(conn, phone.login)
        closed(conn)
    with connect(pin) as conn:
        phone = Phone(conn, key)
        phone.frame(b"N", b"pay.example")
        phone.stable("pay.example")
        assert phone.challenge() != req
        send(conn, proof(key, req))
        closed(conn)
    with connect(pin) as conn:
        phone = Phone(conn, key)
        phone.frame(b"H", b"pay.example")
        phone.stable("pay.example", flags=11)
        phone.frame(b"A", status=2)
        phone.frame(b"D", seq=0, status=1)
        identity = phone.challenge(identity=True)
        # Even on the same frame with the same nonce, approval of card cannot
        # be repurposed by changing the envelope to claim identity approval.
        send(conn, b"D" + proof(key, b"C" + identity[1:])[1:])
        closed(conn)
    with connect(pin) as conn:
        phone = Phone(conn, key)
        phone.frame(b"H", b"pay.example")
        for mode, event in [("change", "changed"), ("navigate", "navigated")]:
            phone.stable("pay.example")
            challenge = phone.challenge(identity=mode == "navigate")
            Page.mode = mode
            wait_event(event)
            time.sleep(0.15)
            send(conn, proof(key, challenge))
            phone.frame(None, status=1)
            assert "shortcut" not in Page.events and "identity" not in Page.events
        # A new same-host route cannot inherit input queued during a read.
        phone.stable("pay.example")
        Page.mode = "replace"
        wait_event("replaced")
        time.sleep(0.15)
        phone.frame(status=1)
        phone.stable("pay.example")
        identity = phone.challenge(identity=True)
        send(conn, proof(key, identity))
        phone.frame(None, status=3)
        wait_event("identity")
        assert "shortcut" not in Page.events
        phone.stable("pay.example", flags=11)
        challenge = phone.challenge()
        send(conn, proof(key, challenge))
        phone.frame(None, status=3)
        wait_event("shortcut")
        assert Page.events.count("shortcut") == 1 and "submitted" not in Page.events
        phone.stable("pay.example")
        image = Image.open(io.BytesIO(phone.image)).convert("RGB")
        hit = next(
            y
            for y in range(200, 700)
            if image.getpixel((220, y))[1] > 210 and image.getpixel((220, y))[0] < 45
        )
        phone.frame(b"T", struct.pack(">HH", 220, hit + 12))
        phone.stable("pay.example", flags=0)
        phone.frame(b"V", status=2)
        phone.frame(b"C", status=2)
        phone.frame(b"D", status=2)
        phone.frame(b"K", b"\x07")
        phone.stable("pay.example")
        phone.frame(b"I", b"demo-input")
        wait_event("typed")
        phone.stable("pay.example")
        phone.frame(b"W", struct.pack(">HHb", 360, 700, 2))
        wait_event("scrolled")
        # A second nomination cannot inject an address or Return in a live form.
        send(conn, b"N" + bytes(4) + b"other.example")
        closed(conn)
    with connect(pin) as conn:
        phone = Phone(conn, key)
        phone.frame(b"H", b"pay.example")
        phone.stable("pay.example", flags=11)
        assert phone.challenge(identity=True) != identity
        send(conn, proof(key, identity))
        closed(conn)
    with connect(pin) as conn:
        phone = Phone(conn, key)
        phone.frame(b"H", b"profile.example")
        phone.stable("profile.example", flags=9)
        phone.frame(b"C", status=2)
        phone.frame(b"A", status=2)
        phone.frame(b"B", status=2)
        send(conn, b"Q")  # Startup only, never a live poll.
        closed(conn)
    with connect(pin) as conn:
        phone = Phone(conn, key)
        phone.frame(b"H", b"other.example")
        phone.stable("other.example")
        assert phone.flags == 1
        phone.frame(b"D", status=2)
        phone.frame(b"C", status=2)
        phone.frame(b"B", status=2)
        send(conn, b"X")
        closed(conn)
    with connect(pin) as conn:
        phone = Phone(conn, key)
        # bad.example is allowlisted but not present on the fixture cert.
        phone.frame(b"H", b"bad.example")
        phone.stable("")
        assert phone.flags == 0
        phone.frame(b"D", status=2)
        phone.frame(b"V", status=2)
        phone.frame(b"C", status=2)
        phone.frame(b"B", status=2)
        send(conn, b"X")
        closed(conn)
    assert "submitted" not in Page.events and Page.events.count("shortcut") == 1
    assert Page.events.count("identity") == 1


@contextmanager
def isolated(script, prepare=jail):
    if not __debug__:
        raise SystemExit("assertions required")
    if len(sys.argv) == 1:
        if os.geteuid() == 0:
            raise SystemExit("run as an unprivileged user")
        os.execvp(
            "unshare",
            [
                "unshare",
                "--user",
                "--map-root-user",
                "--mount",
                "--fork",
                "--pid",
                "--net",
                "--mount-proc",
                sys.executable,
                "-B",
                script,
                os.readlink("/proc/self/ns/net"),
            ],
        )
    assert (
        os.getuid() == 0
        and os.getpid() == 1
        and os.readlink("/proc/self/ns/net") != sys.argv[1]
    )
    assert socket.if_nameindex() == [(1, "lo")]
    sp.run(["ip", "link", "set", "lo", "up"], check=True)
    sp.run(["ip", "addr", "add", HOST + "/32", "dev", "lo"], check=True)
    with tempfile.TemporaryDirectory(dir=os.environ.get("JCODE_SCRATCH_DIR")) as name:
        tmp = Path(name)
        profile = tmp / "state/firefox-home/profile"
        profile.mkdir(parents=True, mode=0o700)
        (tmp / "state").chmod(0o700)
        cmd = prepare(tmp)
        key = ec.generate_private_key(ec.SECP256R1())
        pin = enroll(cmd, key)
        with site(tmp, profile):
            yield tmp, cmd, key, pin


@contextmanager
def serve(cmd, *options):
    with sp.Popen(
        cmd + ["serve", *options], stderr=sp.PIPE, stdout=sp.PIPE
    ) as server:
        try:
            yield
            wait_browser_closed()
        finally:
            server.terminate()
            out, err = server.communicate(timeout=10)
            assert b"demo-input" not in out + err and b"demo-only" not in out + err


@contextmanager
def fixture(script, prepare=jail):
    with isolated(script, prepare) as (tmp, cmd, key, pin), serve(
        cmd,
        "--vault-menu",
        "--last-identity-on",
        "pay.example",
        "--last-identity-on",
        "bad.example",
        "--last-identity-on",
        "profile.example",
        "--last-card-on",
        "pay.example",
        "--last-card-on",
        "bad.example",
    ):
        yield tmp, key, pin


if __name__ == "__main__":
    with fixture(__file__) as (_, key, pin):
        test_setup(key, pin)
        test_session(key, pin)
    print(
        "PASS: offline enrollment, TLS, device consent, stale/replay denial, real Firefox, domain-restricted shortcut, manual control, isolated shortcut setup and disconnect. No payment submitted."
    )
