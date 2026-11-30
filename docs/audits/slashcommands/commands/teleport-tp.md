# `/teleport`, `/tp`

Claude commands: /teleport /tp
Parity: Missing handoff command

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) documents a cloud-session picker that loads the conversation into the terminal and requires a claude.ai subscription. The [cloud-to-terminal guide](https://code.claude.com/docs/en/claude-code-on-the-web#from-cloud-to-terminal) supplies the handoff context. Pulling a cloud conversation into a local execution environment differs from remotely controlling the original host.

## Jcode equivalent and handler

No `/teleport` or `/tp` in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`commands_cloud.rs`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_cloud.rs) and [`commands_remote.rs`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_remote.rs) provide adjacent cloud/remote flows. Their existence is not evidence of Claude-style cloud transcript and repository transfer.

## Parity classification

Missing command and unestablished equivalent handoff contract.

## Import recommendation

Design an explicit cloud-to-local import showing source, repository mapping, uncommitted changes, tool availability, and the host on which the next action runs.

## Acceptance scenarios

Import an isolated cloud fixture with a changed branch and uncommitted patch. Preserve conversation ordering, reject a mismatched repository, and never silently overwrite local work or reuse remote credentials.

## Confidence, unknowns, and evidence

Medium. Command absence is source-backed, but cloud backend behavior was not exercised. No session was transferred.
