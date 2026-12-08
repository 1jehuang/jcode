#!/usr/bin/env bash
# Run the jcode-sys tests that Miri can actually interpret.
#
# Most of jcode-sys calls foreign functions (inotify, openpty, mkdirat, ...)
# that Miri cannot emulate, so those are covered by the normal test suite.
# Miri checks the pieces with real pointer/buffer logic: the evdev event
# encoding/decoding over a pipe and the poll/read wrappers.
set -euo pipefail
cd "$(dirname "$0")/.."
TOOLCHAIN="${MIRI_TOOLCHAIN:-nightly-2026-10-08}"
export MIRIFLAGS="${MIRIFLAGS:--Zmiri-disable-isolation}"
for test in \
    linux::evdev::tests::events_round_trip_through_a_pipe \
    unix_io::tests::pipe_poll_read; do
    rustup run "$TOOLCHAIN" cargo miri test -p jcode-sys -- --exact "$test"
done
