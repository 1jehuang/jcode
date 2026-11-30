# `/status`

Claude commands: /status
Parity: different-name, partial

Claude opens the Settings interface's Status tab, showing version, model, account, connectivity, and session kind. Background sessions distinguish attached and unattended jobs. It works while Claude is responding.

Jcode distributes related information between [auth status](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/auth_account_commands.rs:9), [context diagnostics](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui.rs:1914), and [version/changelog output](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui.rs:1755). No `/status` entry was identified in the examined built-in registry and shared local dispatcher. Data availability does not establish a unified status surface or non-blocking behavior.

Parity is **different-name**, with a missing aggregate command. Add a read-only `/status` view combining session identity, active provider/account route, model, binary/daemon versions, and connectivity. Reuse existing data without triggering login or altering defaults.

Acceptance should open status while idle and during streaming, with disconnected transport and unknown remote fields. Values must identify the serving daemon rather than only the launcher. Account labels must omit credentials. Closing the view must preserve drafts and work.

Confidence is high for the bounded command gap and documented fields, medium for all underlying diagnostics until exercised together. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
