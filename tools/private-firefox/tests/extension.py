#!/usr/bin/env python3
"""Optional Linux Firefox UI check. Only runs inside acceptance.py's offline jail.

A disposable extension fills only the offline fixture. CSS checks both
dummy field values. No screenshots, credentials or real data are used.
"""

import io
import json
import struct
import time
from pathlib import Path

from PIL import Image

from acceptance import Page, Phone, closed, connect, fixture, jail, proof, send


# The shipping host does not automate system file choosers. Inside bubblewrap
# only, a test launcher loads one temporary extension before phone control.
# This fixed 800x1040 UI path is specific to native Linux Firefox in en-US.
LAUNCHER = """#!/bin/sh
set -eu
(
    sleep 2.5
    browser=$(xdotool getwindowfocus)
    xdotool key ctrl+l
    xdotool type 'about:debugging#/runtime/this-firefox'
    xdotool key Return
    sleep 2
    xdotool mousemove 590 298 click 1
    sleep 1.6
    xdotool key ctrl+l
    sleep .4
    xdotool type '/var/lib/jcode-private-firefox/demo/manifest.json'
    sleep .5
    xdotool key Return
    sleep 2
    # No window manager to restore focus after the file chooser.
    xdotool windowfocus --sync "$browser"
    touch /var/lib/jcode-private-firefox/demo/loaded
) &
exec /usr/lib/firefox/firefox "$@"
"""


def prepare(tmp):
    native = Path("/usr/lib/firefox/firefox")
    assert native.is_file() and not native.samefile("/usr/bin/firefox")
    demo = tmp / "state/demo"
    demo.mkdir()
    manifest = {
        "manifest_version": 2,
        "name": "Offline shortcut test",
        "version": "1.0",
        "browser_action": {"default_popup": "menu.html"},
        "commands": {
            "card": {"description": "Card test (no data)"},
            "identity": {"description": "Identity test (no data)"},
            "_execute_browser_action": {"suggested_key": {"default": "Ctrl+Shift+U"}},
        },
        "background": {"scripts": ["demo.js"]},
        "content_scripts": [{"matches": ["https://pay.example/plain"], "js": ["fill.js"]}],
    }
    (demo / "manifest.json").write_text(json.dumps(manifest))
    (demo / "demo.js").write_text(
        """browser.commands.onCommand.addListener(async name => {
  const [tab] = await browser.tabs.query({active:true, currentWindow:true});
  await browser.tabs.sendMessage(tab.id, name);
});"""
    )
    (demo / "fill.js").write_text(
        """browser.runtime.onMessage.addListener(name => {
  if (name === 'identity') document.getElementById('identity').value = 'Fixture Street';
  if (name === 'card') document.getElementById('card').value = 'NOT-A-CARD';
});"""
    )
    (demo / "menu.html").write_text(
        "<!doctype html><style>body{width:290px;height:300px;background:#148c64}</style>Test menu"
    )
    wrapper = tmp / "fixture-launcher"
    wrapper.write_text(LAUNCHER)
    wrapper.chmod(0o755)
    cmd = jail(tmp)
    return [*cmd[:-1], "--ro-bind", wrapper, "/usr/bin/firefox", cmd[-1]]


def marker(phone, point, expected):
    rgb = Image.open(io.BytesIO(phone.image)).convert("RGB").getpixel(point)
    assert max(abs(a - b) for a, b in zip(rgb, expected)) < 15, (rgb, expected)


def exercise(tmp, key, pin):
    with connect(pin) as conn:
        phone = Phone(conn, key)
        phone.frame(b"Q")
        deadline = time.monotonic() + 25
        while not (tmp / "state/demo/loaded").exists():
            assert time.monotonic() < deadline, "temporary add-on setup timed out"
            time.sleep(0.1)
        phone.stable("", flags=0)

        def visit(url, host="", flags=0):
            phone.frame(b"K", b"\x06")
            phone.stable("", flags=0)
            phone.frame(b"I", url)
            phone.stable("", flags=0)
            phone.frame(b"K", b"\x02")
            phone.stable(host, flags)

        def tap(x, y, flags=0):
            phone.frame(b"T", struct.pack(">HH", x, y))
            phone.stable("", flags)

        visit(b"about:addons")
        tap(766, 160)  # Tools
        tap(563, 433)  # Manage Extension Shortcuts
        # Two unassigned commands below Activate toolbar button.
        for y, identity in [(327, False), (369, True)]:
            tap(565, y, flags=20)
            phone.frame(b"V", status=2)  # Never bind a menu key to a fill action.
            phone.frame(b"C", status=2)
            phone.frame(b"D", status=2)
            phone.frame(b"A" if identity else b"B", seq=0, status=1)
            send(conn, proof(key, phone.challenge(setup=True, identity=identity)))
            phone.frame(None, status=3)
            phone.stable("", flags=0)

        visit(b"https://pay.example/plain", "pay.example", flags=11)
        phone.frame(b"V", status=3)
        # The extension popup owns focus. Its content must not inherit
        # the HTTPS tab's verified identity or either shortcut capability.
        phone.stable("", flags=0)
        marker(phone, (610, 250), (20, 140, 100))
        phone.frame(b"C", status=2)  # No Quick Fill through a popup.
        phone.frame(b"D", status=2)
        phone.frame(b"K", b"\x04")  # Escape
        phone.stable("pay.example", flags=11)
        marker(phone, (415, 507), (221, 221, 221))
        send(conn, proof(key, phone.challenge(identity=True)))
        phone.frame(None, status=3)
        phone.stable("pay.example", flags=11)
        marker(phone, (415, 507), (17, 102, 250))
        send(conn, proof(key, phone.challenge()))
        phone.frame(None, status=3)
        phone.stable("pay.example", flags=11)
        marker(phone, (415, 507), (250, 17, 222))
        assert not Page.events
        # Only the simulated phone's separate, explicit tap submits this
        # offline form. No values have a name, so none can be sent.
        phone.frame(b"T", struct.pack(">HH", 415, 507))
        deadline = time.monotonic() + 5
        while not Page.events and time.monotonic() < deadline:
            time.sleep(0.05)
        assert Page.events in (["manual-submit"], ["manual-submit?"]), Page.events
        send(conn, b"X")
        closed(conn)


if __name__ == "__main__":
    with fixture(__file__, prepare) as args:
        exercise(*args)
    print("PASS: Firefox extension menu, two approved dummy fills and manual-only offline submit. No real vault or payment.")
