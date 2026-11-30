# `/reload-memory`, unconfirmed spelling

Claude commands: /reload-memory
Parity: Unconfirmed command

## Claude behavior, version, and gates

Neither the [current catalog](https://code.claude.com/docs/en/commands) nor a bounded search of the current [changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md) established this spelling. The extracted literal-name command objects also did not contain it. This is an investigation entry, not a claim that 2.1.332 ships the command. Instruction reload behavior in [memory documentation](https://code.claude.com/docs/en/memory) must not be converted into an invented slash command.

## Jcode equivalent and handler

No same-name entry in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). Jcode captures bootstrap instructions in [`agent.rs`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/agent.rs:353), while `/memory` toggles memory behavior and `/agent reload` reloads a selected profile. Those are separate contracts.

## Parity classification

Unconfirmed Claude command, no import target established.

## Import recommendation

Do not advertise an alias without installed registration/dispatch evidence. A future instruction reload operation should show the exact effective diff and preserve session provenance.

## Acceptance scenarios

Confirm registration and full dispatch before any compatibility promise. For a new Jcode operation, edit an isolated instruction file and prove precisely when new guidance enters the session.

## Confidence, unknowns, and evidence

Low on Claude existence, high on the bounded search result. Dynamic registrations and incomplete extraction prevent an exhaustive absence claim. No instructions were reloaded.
