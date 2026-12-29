#!/usr/bin/env python3
"""Optional offline item launch and simulated checkout. Run with python3 -B checkout.py."""

import select
import shutil
import struct
from contextlib import contextmanager

from acceptance import (
    Page, Phone, browser_running, closed, connect, isolated, packet, proof,
    send, serve, wait_browser_closed, wait_event,
)

LAUNCH = b"L" + bytes(4)
ITEM = b"item/v1/homedepot/329867052/1"
DEMO = b"item/v1/sandbox/flat-stone-34-white/1"


def hold_and_resume(phone):
    # Return to agent stops frame requests without handing over the socket.
    # Stay idle past the helper's four-second input deadline, not the lease.
    events = list(Page.events)
    conn = phone.conn
    assert not conn.pending() and not select.select([conn], [], [], 4.25)[0]
    assert browser_running() and Page.events == events
    down = struct.pack(">HHb", 400, 520, 3)  # PrivateFirefoxHandoff.scroll
    phone.frame(b"W", down, status=1)  # The old view is no longer actionable.
    phone.frame()  # Fresh read after the simulated phone unlocks.
    assert phone.host == "www.homedepot.com" and phone.flags == 9
    assert Page.events == events
    phone.frame(b"W", down)
    wait_event("scrolled")
    phone.stable("www.homedepot.com", flags=9)
    assert Page.events == [*events, "scrolled"]


def listing(key, pin):
    for request in (
        LAUNCH + b"https://www.homedepot.com/s/329867052",
        LAUNCH + ITEM + b"?checkout",
        LAUNCH + ITEM + b"/buy",
        b"L\0\0\0\1" + ITEM,
    ):
        with connect(pin) as conn:
            Phone(conn, key)
            send(conn, request)
            closed(conn)
            assert not browser_running() and not Page.events
    with connect(pin) as conn:
        phone = Phone(conn, key)
        phone.frame(b"L", ITEM)
        wait_event("ready")
        phone.stable("www.homedepot.com", flags=9)
        assert "/s/329867052" in Page.events
        hold_and_resume(phone)
        send(conn, LAUNCH + DEMO)  # Never transition from a live page to checkout.
        closed(conn)
    wait_browser_closed()
    assert not {"identity", "shortcut", "submitted"}.intersection(Page.events)


OFFER = b"shop.example|flat-stone-34-white|1|5900|0|531|6431|USD|home-demo|test-wallet|once"
ENABLED = "--sandbox-checkout"


@contextmanager
def order(key, pin):
    with connect(pin) as conn:
        Phone(conn, key)
        send(conn, LAUNCH + DEMO)
        reply = packet(conn)
        assert not browser_running()
        yield conn, reply
        assert not browser_running()


def result(key, pin, expected):
    with order(key, pin) as (conn, reply):
        assert reply == expected
        closed(conn)


def checkout(tmp, cmd, key, pin):
    state = tmp / "state"
    reserved = state / "sandbox-shop-example.reserved"
    receipt = state / "sandbox-shop-example.receipt"
    with serve(cmd):
        result(key, pin, b"demo:disabled")
    assert not reserved.exists() and not receipt.exists()
    # Snapshot only the disposable pairing, before Firefox or either order.
    shutil.copytree(state, tmp / "fresh")
    with serve(cmd, ENABLED, "--vault-menu", "--last-identity-on", "www.homedepot.com"):
        listing(key, pin)
        stale = None
        for case in ("kind", "quote", "replay", "valid"):
            with order(key, pin) as (conn, challenge):
                assert challenge[:1] == b"Z" and challenge[33:] == OFFER
                assert challenge != stale
                if case == "kind":
                    response = proof(key, b"C" + challenge[1:])
                elif case == "quote":
                    response = proof(key, challenge[:33] + OFFER.replace(b"6431", b"6432"))
                elif case == "replay":
                    response = proof(key, stale)
                else:
                    response = proof(key, challenge)
                send(conn, response)
                if case == "valid":
                    assert packet(conn) == b"demo:confirmed"
                closed(conn)
                if case != "valid":
                    assert not reserved.exists() and not receipt.exists()
                stale = challenge
        result(key, pin, b"demo:already-confirmed")
    assert reserved.read_bytes() == receipt.read_bytes() == OFFER

    # Independent order: drop the connection without reading its confirmation.
    state.rename(tmp / "complete")
    (tmp / "fresh").rename(state)
    with serve(cmd, ENABLED):
        with order(key, pin) as (conn, challenge):
            assert challenge[:1] == b"Z" and challenge[33:] == OFFER
            send(conn, proof(key, challenge))
            assert conn.recv(1)  # Only the first byte of the packet length.
        assert reserved.read_bytes() == receipt.read_bytes() == OFFER
        before = receipt.stat()
    with serve(cmd, ENABLED):
        result(key, pin, b"demo:already-confirmed")
    assert receipt.stat() == before
    receipt.rename(tmp / "missing-receipt")  # Simulate reservation without dispatch.
    with serve(cmd, ENABLED):
        result(key, pin, b"demo:unknown")
    assert not receipt.exists() and reserved.read_bytes() == OFFER
    assert "submitted" not in Page.events


if __name__ == "__main__":
    with isolated(__file__) as args:
        checkout(*args)
    print("PASS: offline listing, held tab, resumed scroll, sandbox approval, replay and recovery. No payment.")
