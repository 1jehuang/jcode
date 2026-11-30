# `/rename`

Claude commands: /rename /name
Parity: partial

Claude's `/rename [name]` updates the session name and prompt bar. Bare invocation generates a name from history. From 2.1.221, rename surfaces replace control/invisible characters with spaces, cap names at 200 characters, and reject names empty after sanitation. Noninteractive invocation is documented.

Jcode's [rename handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1754) requires a name or `--clear`. It calls `rename_title`, saves the session, invalidates picker caches, and updates the terminal title. Empty invocation prints usage. The shared [rename_title implementation](/Users/siavash/Projects/jcode/crates/jcode-base/src/session.rs:970) trims whitespace and rejects empty text, but does not implement Claude's 200-character cap or control/invisible replacement.

Installed 2.1.332 [command objects](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json) additionally register the alias `/name` on both rename variants at original offsets 319523184 and 319523387. This artifact alias is not listed in the current public command row. It should be documented as shipped static evidence, not assumed available in every mode.

Parity is **partial**. Add a deliberate auto-title path for bare `/rename`, and centralize title sanitation where all title writers share it. Preserve `--clear`. Report save failure without claiming that a new title is durably stored.

Acceptance should cover Unicode titles, control characters, invisible-only input, long names, duplicate names, persistence failures, generated-title failure, and clearing a custom title. The picker, terminal title, saved record, and remote client must agree. Use task-owned sessions, not user history.

Confidence is high for the parser and save flow, medium for all title writers until their shared implementation is inspected. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21221).
