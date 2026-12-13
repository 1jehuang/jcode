---
title: jcode TUI layout map
author: Jawed-lol
date: 2026-12-13
branch: master
id: l-97880a96
scope: repo
status: active
src: agent
touches:
  - crates/jcode-tui/src/tui/ui.rs
  - crates/jcode-tui/src/tui/ui_header.rs
  - crates/jcode-tui/src/tui/ui_input_status_rendering.rs
---

# TUI layout architecture (jcode-tui)

Frame draw entry: `draw()` at crates/jcode-tui/src/tui/ui_frame_rendering.rs:85,
composition in `draw_inner` at crates/jcode-tui/src/tui/ui.rs:2632.

Vertical chunk stack inside the chat column (ui.rs:3174-3207), top to bottom:
messages (includes startup header) / retired queue row / retired swarm strip /
status line (1 row) / notification / inline UI / inline gap / input /
overscroll status line (1 row) / idle donut. Status line is `chunks[3]`
(record_status_area at ui.rs:3223) and the input-adjacent session facts row is
`chunks[8]` (draw_overscroll_status).

Two distinct status rows exist and are easy to confuse:
- `draw_status` (crates/jcode-tui/src/tui/ui_input_status_rendering.rs:42) renders
  the live turn phase/spinner/token/queue line; it swaps to warnings or idle tips
  when not processing.
- `draw_overscroll_status` (crates/jcode-tui/src/tui/ui_input.rs:1056) renders
  session facts (dir, branch, git, context, cost, provider, model, effort) with
  `overscroll_fit_facts` progressive dropping as the terminal narrows.

Startup header: `build_header_sections` (crates/jcode-tui/src/tui/ui_header.rs:1120)
splits a persistent block (product line, server:, client:, model line, version)
from a secondary block (account router, mcp, skills, working dir). Every line is
fitted by `fit_header_lines` (ui_header.rs:17) which budgets `width-1` cells and
truncates with an ellipsis so a header row can never wrap - this is the
AGENTS.md "UI chrome must not wrap" rule encoded in code.

Frame-time color policy is centralized: `adapt_buffer_for_display` at
crates/jcode-tui-style/src/theme_mode.rs (apply palette overrides, light-theme
luminance flip, contrast repair) called once at the end of `draw`
(ui_frame_rendering.rs:148). So any new widget only needs role colors, not its
own light/dark handling. But hundreds of ad hoc `rgb(...)` literals bypass roles;
crates/jcode-tui-style/src/palette_literals.rs is the generated inventory used by
a coverage test.
