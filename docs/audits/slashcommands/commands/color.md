# `/color`

Claude commands: /color
Parity: collision

Claude's `/color [color|default]` changes the current session's prompt bar. It accepts a documented small palette, chooses a random color with no argument, resets with `default`, and syncs to Remote Control. Noninteractive use is documented.

Jcode's [color parser](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_colors.rs:21) treats `/color` as an alias of `/colors`. It lists palette roles or changes persistent role colors, supports harmony/generation operations, and exports configuration. [Saving](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_colors.rs:248) reloads configuration before mutating its color section. This is broader and differently scoped than a session prompt-bar accent.

Parity is a **collision**. Preserve `/colors` and its existing singular alias, and introduce an explicit session-accent operation if needed. Migration help should explain that `/color` currently edits or inspects the palette rather than choosing a random session marker.

Acceptance should prove session accent isolation, reset, named/invalid colors, and remote sync without modifying persistent palette roles. Existing `/colors <role> <hex>` must retain its save behavior. Neither operation was run against user settings here.

Confidence is high for parser semantics. The artifact lane recovered local-JSX and gated local 2.1.332 registrations whose description explicitly names session prompt-bar color. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [artifact inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/01-claude-code-inventory.md), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
