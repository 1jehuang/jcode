# `/theme`

Claude commands: /theme
Parity: missing

Claude offers auto light/dark matching, light/dark variants, daltonized accessible themes, ANSI palette themes, and custom themes from user files or plugins. The picker can create a custom theme. These are selectable theme contracts, not just arbitrary role colors.

Jcode's [palette commands](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_colors.rs:21) inspect and persist individual roles, generate palettes, score harmony, and export TOML. Automatic detection also exists. No local `/theme` handler was found in the examined registry/dispatcher. Its appearance in [SSH's unsupported list](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:130) only establishes rejection in that mode, not local implementation.

Parity is **missing** for the picker, with partial underlying color capability. Add named presets, auto mode, accessible variants, and preview/rollback around the existing palette store. Define whether custom theme files and plugin themes are supported before claiming import compatibility.

Acceptance should preview and cancel a theme, save one, restart, change terminal background, and verify contrast plus narrow-width rendering. Invalid custom files must preserve the last valid palette. Test client-local scope over SSH. This audit did not change the live theme.

Confidence is high for the source-visible distinction. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [custom themes](https://code.claude.com/docs/en/terminal-config#create-a-custom-theme), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
