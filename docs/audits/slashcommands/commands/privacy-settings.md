# `/privacy-settings`

Claude commands: /privacy-settings
Parity: Different privacy controls

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) describes viewing/updating privacy preferences or opening their claude.ai location. Only Pro, Max, and Ultra subscribers are eligible. Installed 2.1.332 byte 320223225 declares a local UI command, an enablement helper, and an Ink requirement. The helper is not itself proof that this account is eligible.

## Jcode equivalent and handler

No matching built-in in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`handle_telemetry_command`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:3533) controls Jcode telemetry. Provider data retention and account training preferences are separate from CLI telemetry and cannot be inferred from that control.

## Parity classification

Missing account-privacy command, adjacent local telemetry controls.

## Import recommendation

Add a privacy summary separating Jcode telemetry, local history, and provider account policies. Link account settings instead of implying Jcode can change unsupported upstream preferences.

## Acceptance scenarios

Display effective local telemetry state without changing it, identify the active provider's account-policy location, and distinguish unavailable account controls from disabled telemetry.

## Confidence, unknowns, and evidence

High for [installed declaration](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json) and public gate. Account settings were not opened or changed.
