# `/add-dir`

Claude commands: /add-dir
Parity: Missing command

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) documents `/add-dir <path>` as an access-root addition, with path completion and a `DirectoryAdded` hook after success. A confirmed addition applies to the next tool call even during a running turn. The [permissions guide](https://code.claude.com/docs/en/permissions#additional-directories-grant-file-access-not-configuration) says most configuration is not discovered from added roots. Most network paths are unsupported. Since 2.1.326, interactive additions outside existing workspace trust require trust first.

## Jcode equivalent and handler

No built-in route in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs) or [dispatch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs). Jcode's session working directory and command-risk path checks are adjacent concepts, not a directory-grant manager. See [`paths.rs`](/Users/siavash/Projects/jcode/crates/jcode-command-risk/src/paths.rs).

## Parity classification

Missing slash command and equivalent documented grant lifecycle.

## Import recommendation

Add canonicalized access roots with separate trust and configuration-discovery policy. Define inheritance for workers and sandbox writes.

## Acceptance scenarios

Add a symlinked root during a turn, reject an unsupported network path, distinguish read access from config loading, and verify only the intended session and children inherit the grant.

## Confidence, unknowns, and evidence

High for official contract and bounded route absence. No access roots or trust settings changed.
