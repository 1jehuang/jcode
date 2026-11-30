# `/keybindings`

Claude commands: /keybindings
Parity: collision

Claude opens its keyboard-shortcuts file for editing. File schema, action contexts, and unsupported remaps belong to the keybindings contract. It is not a terminal-shortcut diagnostic report.

Jcode's [keybindings alias](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:800) routes to `/keys`. It obtains a cached or refreshed system keymap snapshot, renders conflicts against configured Jcode bindings, and posts a status notice. Arguments `refresh`, `rescan`, and `reload` force a new scan. Editing is instead possible through `/config edit`.

Parity is a **collision**. Retain useful diagnostics and add an explicit edit operation that opens the relevant Jcode configuration section. If the bare command changes later, preserve a `/keys` route and document the migration. Do not copy Claude's action names into Jcode config without mapping contexts.

Acceptance should distinguish query, refresh, and edit, preserve unrelated config, handle a missing editor, and show conflicts from an isolated fixture. Over SSH, editing and diagnosis must clearly target the displaying terminal or remote host as intended.

Confidence is high for source-visible behavior. Installed 2.1.332 static findings identify a local keybindings registration gated by `JEe()`, noninteractive false, workspace false, and loader `chunk-2xsm5ev7.js`. The predicate result was not executed. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [keybindings](https://code.claude.com/docs/en/keybindings), [artifact inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/01-claude-code-inventory.md), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332).
