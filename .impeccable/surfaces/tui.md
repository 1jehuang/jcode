---
version: 1
slug: "tui"
primary_target: "tui"
related_targets: []
---

Scope: the jcode terminal UI (TUI) — header shell, status line, transcript, composer
row, and overscroll footer, plus the palette roles that colour them.
Mode: operate (an operator reads state and acts fast; terminal surface, 40-200+ cols,
SSH/tmux, single logical row per visual row, chrome truncates with ellipsis).
Audience: developers and power users running several agents at once, reading at a
glance and typing the next command without pausing.
Job: answer three questions in one glance without scrolling —
  1. turn status (is work running, how long, how fast, what tool)
  2. cost / quota (session cost, account/limit remaining)
  3. which agent is stuck (live vs stale, stale age, queued work)
Proof: PRODUCT.md (terminal platform; success = fast machine + operator never loses
the thread across 40-200+ col SSH/tmux context).
Constraints: AGENTS.md UI contracts — no wrapping chrome, Unicode-cell-accurate
truncation, reuse the info-widget limit-bar renderer for usage indicators, one
logical row per visual row at narrow widths. The operator relies on density and
speed; the failure mode to avoid is losing either.## Direction contract

**THESIS:** Two dense columns around a narrow control rail on the left and one full-width
transcript on the right: the transcript keeps the operator's whole reading width, and the
rail carries only the machine facts a fleet run needs. It refuses the four-panel rail of
chambers (a rail that ate the transcript's width), the turn-gauge sheet (an SPC chart in a
terminal), and the soundings rail (a decorative depth gauge on a live line). A rule, a
cell, a pill, a bar — every state is a printed mark, nothing animated.

**OWN-WORLD:** A hand-ruled press sheet in a terminal. Ground #0f1210 paper over a #10130f
sheet and a #0b0e0a rail (dark; the operator's room, SSH/tmux, dim). Ink #dfe0d5, rule
#2b2f26, hush #6f7566 for everything durable-but-not-current, live green #8fbf6a for
running/healthy/prompt, warn red #d9705b for stuck/warn segments. Cells are laid out
`index · name · gauge`, pills are hairline boxes. Restrained palette: one accent plus ink
and rule, because the mode's rules still ask colour to do real jobs — live vs stuck, used
vs free. Removed chrome, the sheet is still legible by row position and rule weight alone.
In jcode this lands as the palette roles in `crates/jcode-tui-style/src/palette.rs`, the
rail cells and pills in the header shell, and the `▰▱` segments of the info-widget
limit-bar renderer (`crates/jcode-tui/src/tui/info_widget_usage.rs:274`) for every usage
indicator.

**STORY:** The operator glances left and knows which session runs, which is stuck, how
full each context is, and how much the run has cost; then reads the transcript at full
width without losing either. No chrome competes with the words.

**FIRST VIEWPORT:** A `20px 1fr 44px`-style rail of control cells (index + name + 6-segment
gauge) on the left; on the right, the status line (`● streaming… 5s · 12.4 tps · ↑18k ↓1.2k
· …/jcode` with cost right), the full-width transcript (user turn, tool calls with
their outputs, agent reply, patch, and a quiet meta line), then the composer row
(`2› send a message, /help for commands  enter`) and the overscroll footer (`saved ·
session-api · main +3 -1 · 5h left · ctx [bar] 38% used`). At 40 cols the rail collapses
to index + gauge and the transcript stays full width; below the rail's minimum the rail
hides and the layout is the existing single column.

**FORM:** Challenger, assigned index 3 of the dealt direction hand, `seed: 96714c16060fdf6d647a99cca99e1535`
(pool `c3b204a1eed6`), reference `.impeccable/mocks/decision/challenger-centre-rail.html`,
chosen by the user over the assigned concept and the two competitive challengers. The
card's honest verdict was *competitive* — "Reads beautifully, but a centre rail in a
terminal fights the transcript's full width and has no live health read" — so this build
resolves the case and the risk: the rail is narrow and left, never centred over the
transcript, and the live health read comes from the rail gauges and state pills
(live/stuck/pending) rather than from an added gauge bank.

**FINISH:** "unreviewed and undocumented is unfinished; this build ends with the finish
review, the verdict, DESIGN.md, and every shipping raster carrying its provenance"
