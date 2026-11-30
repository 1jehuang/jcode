# `/cd`

Claude commands: /cd
Parity: Missing command

## Claude behavior, version, and gates

The [reference](https://code.claude.com/docs/en/commands#all-commands) documents `/cd <path>` as moving the session working directory while retaining its conversation. The [permissions guide](https://code.claude.com/docs/en/permissions#move-the-session-to-another-directory) distinguishes this from adding a file-access root and describes configuration changes. Path completion is documented. It is a local state operation rather than a prompt asking the model to execute shell `cd`.

## Jcode equivalent and handler

No `/cd` entry in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs) or [dispatch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs). [`active_working_dir`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:2619) reads the saved session directory. A shell command's directory change cannot establish a session-wide transition or instruction reload.

## Parity classification

Missing session-directory command.

## Import recommendation

Implement an atomic session-directory transition with visible trust, instructions, MCP, and skill effects. Keep old conversation provenance visible.

## Acceptance scenarios

Move between two fixture repositories with different instructions and MCP settings, retain conversation, reject a missing directory without partial updates, and resume with the new directory. Test an active worker explicitly.

## Confidence, unknowns, and evidence

High for command absence within inspected paths. No directory transition was executed. Full Claude reconfiguration details remain governed by the linked permissions reference.
