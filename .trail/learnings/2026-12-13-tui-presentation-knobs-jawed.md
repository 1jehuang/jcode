---
title: TUI presentation knobs
author: Jawed-lol
date: 2026-12-13
branch: master
id: l-1c08967f
scope: repo
status: active
src: agent
touches:
  - crates/jcode-config-types/src/display.rs
  - crates/jcode-tui-style/src/presets.rs
  - crates/jcode-tui-render/src/lib.rs
  - crates/jcode-tui/src/tui/ui_box.rs
  - crates/jcode-tui/src/tui/ui_input.rs
  - crates/jcode-tui/src/tui/ui_header.rs
  - crates/jcode-base/src/config/default_file.rs
---

A new TUI presentation knob has to land at four layers or it is half a feature:
declare the field in jcode-config-types/src/display.rs behind
serde_lenient::lenient_enum, default it to the historical rendering, read it
inside the draw function rather than threading a parameter through the call
sites, and document it in crates/jcode-base/src/config/default_file.rs. The doc
layer is not optional polish: most users read the generated config rather than
the docs, and `default_config_template_documents_colors` exists because missing
that step once cost a ticket. The lenient-enum wrapper is the same idea: one
typo discarding the whole config file (issue #689) costs the user more than the
feature buys, and a lenient default must never change the historical look.

The honest lever for narrow terminals is row selection rather than truncation,
because fit_header_lines already truncates each header row to width-1 cells to
satisfy the no-wrap rule, so a header-density knob is the only way to buy
vertical space without breaking chrome. Mode glyphs in the composer are
structural and must stay hard-coded: \$ is shell mode, … is processing, » is a
skill, login> is the login prompt, and each tells the user what Enter will do,
so only the ordinary chat prompt belongs behind a configurable glyph.

A preset stored as a materialized `[display.colors]` map beats a new palette
format: it rides the existing persistence path, so init, reload, /colors
export, and light-mode adaptation keep working unchanged, and detection by
exact match keeps a hand-edited palette honest as "custom" rather than
silently claiming the preset it drifted from. Box borders work the same way at
the render layer: keeping render_rounded_box as the entry point and delegating
to jcode_tui_render::render_box with a configured glyph set preserves the
historical output by construction, so ~22 call sites never change.

Tuning a palette against the harmony scorer needs an offline replica of the
scorer to iterate in seconds, with the real Rust test as the gate. The
constraints that matter: semantic roles pinned to conventional hues (success
green ~150°, warning amber ~92°, error red ~18° in Oklab), and
must-distinguish separation carried by lightness delta rather than chroma,
because under red-green CVD hue separation collapses onto the blue-yellow
axis while lightness survives.
