# `/remote-env`

Claude commands: /remote-env
Parity: Missing cloud environment selector

## Claude behavior, version, and gates

The [cloud environment guide](https://code.claude.com/docs/en/cloud-environments#select-an-environment-from-the-cli) and [catalog](https://code.claude.com/docs/en/commands#all-commands) describe choosing the default environment for cloud sessions started from CLI. Installed byte 320236800 declares local UI, `claude-ai` and `console-profile` availability, a policy gate, and enablement/visibility helpers. It selects a cloud environment, not the local shell environment.

## Jcode equivalent and handler

No same-name route in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`commands_cloud.rs`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_cloud.rs) manages adjacent cloud workflows. It does not establish selection of a hosted environment with Claude-compatible resources.

## Parity classification

Missing command and unestablished equivalent environment-selection contract.

## Import recommendation

Expose environment identity, repository access, setup script, network policy, and execution host only after the backend can persist and honor that selection.

## Acceptance scenarios

Select a fixture environment, start a cloud task, and verify it uses the selected configuration. Handle a revoked environment without silently choosing another one.

## Confidence, unknowns, and evidence

High for [registration](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json), medium for hosted behavior. No environment changed or task launched.
