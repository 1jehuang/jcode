# `/__remote-workflow`

Claude commands: /__remote-workflow

Parity: conditional

Claude 2.1.332 registers this hidden local object at binary byte offset **320237513**. Its description limits it to running a workflow script delivered in the session environment for server-launched sessions. It supports noninteractive execution, disables model invocation, and loads `chunk-svxqmnq8.js`. See [registry evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json). The description is not proof that the lazy handler enforces every stated boundary.

A bounded literal search of Jcode's `state_ui_input_helpers.rs`, `commands_dispatch.rs` and `commands.rs` found no matching route. Jcode's [remote dispatch rules](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:284) explicitly distinguish remote handling from local fallback. That is relevant architecture, not workflow-script parity.

Import the server-to-session handoff contract only if needed. Keep it separate from a user-facing prompt skill. Acceptance should bind a workflow payload to the intended session and origin, reject missing or mismatched handoffs, report completion once, and avoid treating an arbitrary typed command as a trusted server event. Confidence is high for registry identity and metadata, limited for uninspected payload validation. No workflow script ran.
