---
title: TUI customization surface
author: Jawed-lol
date: 2026-12-13
branch: master
id: l-c5affc17
scope: repo
status: active
src: agent
touches:
  - crates/jcode-config-types/src/display.rs
  - crates/jcode-tui/src/tui/theme_detect.rs
  - crates/jcode-tui/src/tui/ui_header.rs
---

# TUI customization surface

Colors: `[display.colors]` is a BTreeMap<String,String> of role -> hex, applied
live by /colors list|role #hex|reset|harmony|export|generate in
crates/jcode-tui/src/tui/app/commands_colors.rs (persist() reloads config,
mutates display.colors, saves, then calls
crate::tui::theme_detect::init_palette()). The palette is a fixed
`[(u8,u8,u8);22]` plus `overridden: [bool;22]` (palette.rs:900) and the 22
`Role` variants are an enum, so a color outside those roles has nowhere to land.
That shape is why preset themes (a named palette chosen with one key) are the
right extension point instead of more per-role parsing.

Theme mode: `[display] theme = "auto"|"dark"|"light"` -> ThemeMode global
(theme_mode.rs:615), resolved through env JCODE_THEME then an OSC 11 terminal
query in crates/jcode-tui/src/tui/theme_detect.rs (120ms timeout, caches silent
terminals, falls back to Dark). Render policy is centralized at frame time:
adapt_buffer_for_display (theme_mode.rs) runs once at the end of draw
(ui_frame_rendering.rs:148), so new widgets only need role colors.

Layout/behavior knobs live in DisplayConfig
(crates/jcode-config-types/src/display.rs:423), documented per key in
crates/jcode-base/src/config/default_file.rs (colors block at 347-369). The
config crate uses `From<String>`/`From<&str>` traits rather than enums for these
values, so a new knob stays TOML-old-compatible by adding a trait impl + default.

Header density is hard, not configured: build_persistent_header_with_auth
(ui_header.rs:707) always emits product/server/client/model/version rows and
build_header_lines_with_auth (ui_header.rs:976) always emits the account router,
mcp, skills and working-dir rows before the transcript. fit_header_lines
(ui_header.rs:17) truncates each row to width-1 cells to satisfy the no-wrap rule,
which means the honest lever for narrow terminals is row selection, not more
aggressive truncation.

Prompt glyph and panel borders are literals in the render path
(ui_input.rs composer, crates/jcode-tui-render chrome), so configurability means
threading a value from DisplayConfig down to those draw functions rather than
adding new rendering code.
