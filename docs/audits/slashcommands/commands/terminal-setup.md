# `/terminal-setup`

Claude commands: /terminal-setup
Parity: platform-specific, partial

Claude's effects depend on the terminal. It installs Shift+Enter mappings in VS Code, Cursor, Devin Desktop, Alacritty, and Zed. Apple Terminal gets an audible-bell change, while iTerm2 gets clipboard access configuration for `/copy`. Native multiline support elsewhere does not imply those setup effects are needed.

Installed [command objects](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json), original offset 319555985, corroborate terminal-dependent descriptions and add a gated Apple Terminal Option-as-Meta path, a screen-reader bell exception, and a terminal-specific GPU-acceleration repair message. Those descriptions suggest additional gated operations, but their actual write handlers were not executed or fully traced here.

Jcode's [handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/terminal_setup_command.rs:14) first detects modified-Enter reporting. If supported, it reports that no change is needed. Otherwise it diagnoses `TERM_PROGRAM` and tmux, resolves the home directory, calls `terminal_setup::apply`, and reports Changed, AlreadyConfigured, Manual, or failure. Its goal is distinct Enter reporting. It does not establish Claude's iTerm clipboard or Apple Terminal bell contract.

Parity is **platform-specific partial**. Keep the diagnosis-first behavior. Add terminal-specific actions only when they solve a Jcode feature and show the exact affected configuration. Separate clipboard setup from newline setup rather than claiming one generic setup operation works everywhere.

Acceptance should use task-owned configuration homes for supported terminals, tmux, already-configured mappings, malformed files, and read-only destinations. Compare exact before/after settings and test the resulting key event. No real terminal preferences were changed during this audit.

Confidence is high for the handler's decision tree, medium for terminal-specific coverage until each backend apply function is exercised. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [terminal configuration](https://code.claude.com/docs/en/terminal-config#enter-multiline-prompts), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
