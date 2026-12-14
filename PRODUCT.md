# Product

<!-- impeccable:product-schema 1 -->

## Platform

terminal (interactive TUI, cross-platform: Linux, macOS, Windows)

## Stack

Rust workspace, ratatui-based TUI in `crates/jcode-tui`. Rendering goes through
one root render function: `crates/jcode-tui/src/tui/ui.rs:2632` (`fn draw_inner`).
Color substitution happens at the single frame-buffer choke point
`crate::theme_mode::adapt_buffer_for_display`, with role defaults in
`crates/jcode-tui-style/src/palette.rs` (`Role::default_rgb()`).

## Users

Developers and power users who run coding agents in a terminal as their daily
work surface. They live in the terminal: their editor, git, and test runner are
one keystroke away, and an agent tool that pulls them out of it is a tax. Many of
them run several agents at once in the same repo (the swarm feature), so they
read more than one conversation per screen and lose context whenever they have
to switch panes to answer "what is that agent doing right now".

## Product Purpose

jcode is a high-performance coding agent CLI. Success is measured by two things:
the machine stays fast and responsive while many agents work in parallel (RAM
per additional session, time to first input), and the operator never loses the
thread. It is also self-developing: it edits, builds, tests, and reloads its own
source, so its own TUI is a surface it must be able to change safely.

## Positioning

Run dozens of agents in parallel without melting your machine. The performance
claims in `README.md` (per-session RAM and time-to-first-input against OpenCode,
pi, Claude Code, and Codex CLI) are the differentiator and must not be casually
reworded. Self-dev is the second: the agent modifies its own TUI and reloads it
live.

## Operating Context

Long sessions in a terminal over SSH, tmux, and sometimes tmux panes as narrow as
one column. Terminal cell widths range from ~40 columns to 200+. Light and dark
terminals, and terminal emulators that lack true color. Users configure the
palette themselves through `/colors` and pick light or dark through `display.theme`,
so the interface must look intentional in either. Sessions run for hours; the
same screen has to survive an empty state, a one-line reply, a full transcript,
and a streaming response. Every screen must remain keyboard-driven, with the
mouse optional.

## Product Truth To Preserve

- The information widgets and the chrome around them carry real operational
  state (model, usage limits, KV cache health, git status, swarm members,
  background tasks, memory activity) and are the reason a power user keeps the
  full layout open.
- Scrolling, selection, copy, inline images, LaTeX, mermaid, and the composer
  are all working features. A redesign must not regress any of them.
- `AGENTS.md` contracts: UI chrome must not wrap and must truncate with an
  ellipsis while counting Unicode display cells; one logical row per visual row
  at narrow widths; reuse the info widget's limit-bar renderer for usage
  indicators rather than inventing a new bar glyph or convention.
- `docs/TUI_COLOR_CONFIGURATION.md` documents that colors resolve through
  semantic roles so any redesign keeps plumbing through roles, not literals.

## Accessibility

Terminal surfaces inherit the terminal's contrast, so palette contrast is
(config-level) real. Keyboard reachability is absolute: every action has a key.
Narrow widths and 8-bit color terminals must stay usable, not degrade into
unreadable glyph soup.

## Brand Commitments

- The jcode brand mark is a drafted torus (`assets/brand/jcode-mark.png`,
  dark variant `assets/brand/jcode-mark-dark.png`). Any wordmark or glyph work
  must stay compatible with it.
- Users can restyle every color at runtime and expect it to apply immediately
  without a restart.

## Voice

Direct, technical, terse. Labels name what they are. No exclamation marks in
chrome copy.

## Open Questions

- Whether the redesign should keep the current information-widget rail model
  (widgets on either side of the transcript) or replace it. [inferred: the rail
  is the load-bearing part of the current layout, but the user asked for a
  redesign, so this is open]