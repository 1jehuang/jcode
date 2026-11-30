# `/reload-skills`

Claude commands: /reload-skills
Parity: Functional overlap through other entry points

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) documents rescanning skill and command directories without restarting, reporting totals and additions/removals. Installed byte 320225464 declares a local command with headless support.

## Jcode equivalent and handler

No same-name built-in in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`/skills list`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_info_helpers.rs:2) refreshes the client snapshot. [`skill_manage`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs) supports reload and reload_all. [`input.rs`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:3793) refreshes on invocation misses. The client/server distinction matters for already-running sessions.

## Parity classification

Functional overlap through different entry points.

## Import recommendation

Add a shared rescan operation and slash wrapper that publishes the updated inventory to client and server and reports removed names.

## Acceptance scenarios

Add, modify, and delete fixture skills while a session stays open. Rescan and invoke the changed content through both slash and tool routes without a restart.

## Confidence, unknowns, and evidence

High for inspected refresh routes and [installed registration](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json). No user skills were modified.
