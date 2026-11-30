# `/cloud-plugins`

Claude commands: /cloud-plugins

Parity: conditional

The installed UI object at byte offset **317795745** chooses whether cloud sessions use plugins enabled on this machine. It requires Ink but not a workspace, and checks `dFo()&&!s.CLAUDE_CODE_DISABLE_PLUGIN_FORWARDING`. It is a verified member of the main table. Its declaration does not establish which plugin files, credentials or settings are forwarded. See [registry evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json).

A literal search across Jcode's `state_ui_input_helpers.rs`, `commands_dispatch.rs` and `commands.rs` found no `/cloud-plugins`. Jcode has a plugin route and cloud-session machinery, but the [central dispatcher](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:122) alone does not prove forwarding parity.

Import suggestion: define an explicit cloud plugin manifest, version identity and account/workspace scope before adding a toggle. Acceptance should launch a task-owned cloud session with forwarding on and off, compare the received plugin set, and verify missing or incompatible plugins produce visible results. Keep credential handling separate from the plugin selection contract. No settings or forwarding state changed here. Confidence is high for the declaration and bounded missing-name search, low for uninspected transfer internals.
