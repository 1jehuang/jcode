# `/statusline`

Claude commands: /statusline
Parity: missing

Claude configures a custom status line from a description or, without arguments, from the shell prompt. Its statusline system executes a configured command and supplies structured session data. This is configuration generation, not a simple visibility toggle.

The installed [command objects](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json) record `statusline` at original binary offset 320245173 as a prompt command, terminal-oriented, requiring a workspace, and disabled for noninteractive and model invocation. Its prompt explicitly refuses setup in safe mode because user settings would not render there. It otherwise uses the supplied description or shell PS1 request. These are static registration/prompt facts, not evidence that configuration was executed.

Jcode has built-in status notices and info widgets, and [context output](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui.rs:2128) exposes their related runtime state. The examined registry and [shared dispatcher](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:229) contain no `/statusline` configurator. Existing widgets do not establish compatibility with Claude's JSON input schema or command execution model.

Parity is **missing**. A useful import is a declarative widget configurator over Jcode's existing renderers. If external commands are supported, define timeouts, redraw scheduling, scope, and escaping explicitly. Usage indicators should reuse Jcode's existing limit-bar renderer.

Acceptance should configure model, directory, and usage widgets, reload them, and test narrow Unicode terminals without chrome wrapping. External-command support would need failure, timeout, and malformed-output cases. No shell-prompt or user-config mutation was performed here.

Confidence is high for the command gap, not a full audit of every widget option. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [statusline contract](https://code.claude.com/docs/en/statusline), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
