---
title: Centre Rail palette, status line, and composer
author: Jawed-lol
date: 2026-12-15
branch: master
id: l-3f2c0d18
scope: repo
status: active
src: agent
touches:
  - crates/jcode-tui/src/tui/ui_theme.rs
  - crates/jcode-tui/src/tui/ui_input.rs
  - crates/jcode-tui/src/tui/send_mode_indicator.rs
  - crates/jcode-tui/src/tui/ui_input_status_rendering.rs
  - crates/jcode-tui/src/tui/ui_input/status_tests.rs
  - crates/jcode-tui/src/tui/ui_header/header_tests.rs
---

# Centre Rail chrome: colour discipline from the mock into the status line and composer

Direction source is the committed mock `.impeccable/mocks/decision/challenger-centre-rail.html`
with the contract in `.impeccable/surfaces/tui.md`; the Olive preset (`StylePreset::Olive`,
commit ff4420bac) already materialized those hex values into the 22 role colors, so
changing a widget never means a new `rgb(...)` literal. Mapping that matched the mock:
live/healthy = `ai_color()` (#8fbf6a), durable telemetry = a new `hush_color()` (#6f7566),
warn = `warning_color()`, fail = `error_color()`, rules = `border_color()`,
ink = `user_color()`. `hush_color()` is defined at crates/jcode-tui/src/tui/ui_theme.rs:15
as `dim_color()` deliberately: it is the ink for settled, permanent telemetry (token
counts, transport, elapsed), which is a different job from soft transient hint dim, so
it deserves a named entry point even though the value is shared.

The status line rebuild (live_processing_status_line, crates/jcode-tui/src/tui/ui_input.rs:681)
applies one rule throughout: the live phase mark and its label take the live colour, and
everything measuring the turn (elapsed, tps, tokens, transport, tool intent) takes hush.
Tool headers follow it too - running_tool_header_spans now takes (spinner, name, detail)
so the tool name reads live and its intent reads hush, dropping the bold accent that made
intent louder than the phase. A settled turn state also takes no trailing ellipsis: once
`stream_message_ended` is set, "streaming…" becomes the turn step name or
"response received, waiting for server" with no ellipsis, because the ellipsis was
promising motion that had already stopped. That rule broke two status tests that had
encoded the ellipsis, and fixing them meant asserting the settled form explicitly
(!contains("saving response…")) rather than deleting the assertion, so the rule stays
pinned.

The composer row takes its prompt number from the live colour and its glyph from hush,
which is why `wrap_input_text_with_ghost` first-line spans switched from
`rainbow_prompt_color(0)` to a new `composer_prompt_number_color()` at
crates/jcode-tui/src/tui/ui_input.rs - the rainbow prompt was decoration that competed
with the only two-colour discipline the rest of the chrome now follows. The send pill
lives in crates/jcode-tui/src/tui/send_mode_indicator.rs and is drawn as a hairline box
(`[label]`) pinned to the right of the last composer row: rule-coloured when Enter is an
ordinary send, live green when it was re-armed as a pending action (queue, new session),
shell-coloured in shell mode. `send_mode_reserved_width_for_composer` returns 0 unless at
least `MIN_COMPOSER_TEXT_CELLS` (8) of text survives beside it, and the same function now
drives wrap, cursor hit-testing, and inline queue-hint geometry through
`composer_right_reserved`, so the pill can never push the caret or ghost text off a row.

Operational lesson worth repeating: the host-wide cargo gate in scripts/dev_cargo.sh
(`acquire_cargo_gate`, ~line 1053, gate actions listed at `cargo_action_needs_gate`
line 1035) can self-deadlock - a wrapper sleeping in `flock -w 30` against
`/run/user/1000/jcode-cargo-build.lock` with no rustc running. Confirm with
`ls -l /proc/<pid>/fd | grep jcode-cargo-build.lock`, then bypass with
`JCODE_CARGO_GATE=off` (documented in that script). A cargo run that hangs with no
compiler CPU is a lock problem, not a compile problem.

Comparing a full suite run to a baseline is only meaningful on the failure set, not the
pass count: the clean tree reported 3841 passed / 10 failed and the WIP tree
3843 / 8, with the same names each time, so the wobble is environment (one run picked up
a scratch temp-dir path `/home/yokiwai/.jcode/scratch/.tmpXXXX` instead of the repo path)
and not a regression signal. Save the sorted failure list from a stashed run and diff it
against the same list with the change applied.
