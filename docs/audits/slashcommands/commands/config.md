# `/config` and `/settings`

Claude commands: /config /settings
Parity: partial

Claude's `/config` opens a preferences interface. `/settings` is an alias. Direct `key=value` arguments can update supported preferences, including in `-p` and Remote Control. `/config --help` lists accepted keys. A direct assignment cannot enable settings that require confirmation in the panel.

Jcode's [config handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:3376) prints the effective configuration. `init`/`create` writes a default file. `edit` opens its path in `$EDITOR` and tells the user to restart for changes. Other arguments produce usage. This is not Claude's panel or key/value mutation API. SSH [rejects local config operations](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:125).

Parity is **partial**. Add a structured preference editor and a validated assignment grammar with a small supported key set. Display scope and whether changes apply live or after restart. An alias `/settings` should be added only alongside accurate help, not described as a panel while it prints TOML settings.

Acceptance should query without writing, set and reject supported/unknown keys, preserve unrelated configuration, handle concurrent saves and editor failures, and prevent direct assignment from bypassing a required confirmation. Check restart-required settings and SSH behavior. User settings were not opened for editing in this audit.

Confidence is high for the local implementation. Installed 2.1.332 static findings include local-JSX config plus a gated local `ge()` variant with alias `settings`. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [settings](https://code.claude.com/docs/en/settings), [artifact inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/01-claude-code-inventory.md), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
