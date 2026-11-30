# `/focus`

Claude commands: /focus
Parity: missing

Claude's focus view shows the last prompt, a compact tool summary with edit statistics, and the final response. Its selection persists. It is available only in fullscreen rendering. Remote Control supports session-only `/focus on|off` from 2.1.281, while VS Code has an independent extension setting.

Jcode has transcript rendering and display settings, but no focus command in the examined [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs:1) and [dispatcher](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:229). Notification compaction and tool-detail settings in [display handlers](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:3217) adjust particular details, not this complete view contract.

Parity is **missing**. Add a presentation-only view filter over retained transcript data. Keep full messages available and distinguish saved view preference from session-only changes.

Acceptance should toggle during streaming, preserve history and tool details for later expansion, show background completions correctly, and retain draft/cursor state. Check persisted defaults versus remote session overrides and narrow terminal widths.

Confidence is high for the bounded command gap and official gates, not full renderer behavior. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [fullscreen](https://code.claude.com/docs/en/fullscreen), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21281). No runtime view change was made.
