# `/project`

Claude commands: /project

Parity: conditional

Claude's local member at byte offset **319470078** assigns a claude.ai Project to this session's usage reports. Its hint accepts a Project ID or claude.ai address, optional `--save`, or `clear [--save]`. It supports noninteractive invocation and requires `C5i()&&w(M$s,!1)`. See [registry evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json). The meaning of persistence under `--save` was not traced through the lazy handler.

The bounded Jcode registry/dispatcher search found no `/project`. Local working-directory and saved-session management in [commands.rs](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1567) does not assign provider-side report attribution.

Import only if provider-side attribution is a supported requirement. Keep local repository identity separate from the remote billing/reporting project. Acceptance should resolve an ID and URL consistently, reject inaccessible projects, demonstrate session-only versus saved assignment, and make clear/remove behavior observable. Confidence is high for declaration semantics, partial for persistence details. No project assignment changed.
