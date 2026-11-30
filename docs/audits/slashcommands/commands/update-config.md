# `/update-config`

Claude commands: /update-config
Parity: Missing bundled settings-edit workflow

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) classifies `/update-config [request]` as a bundled prompt skill. Claude edits the matching settings file for permission rules, environment variables, or hooks. Theme/model settings use `/config` instead. The [settings guide](https://code.claude.com/docs/en/settings) defines scope and precedence, which are part of a correct edit.

## Jcode equivalent and handler

No core same-name entry in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`handle_config_command`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:3225) handles selected concrete controls. [`config.rs`](/Users/siavash/Projects/jcode/crates/jcode-base/src/config.rs) defines Jcode's TOML configuration, distinct from Claude JSON.

## Parity classification

Missing model-driven edit workflow, existing concrete settings handlers.

## Import recommendation

Use schema-aware patches with explicit effective scope and validation. Do not ask a generic imported skill to copy Claude JSON settings into Jcode TOML.

## Acceptance scenarios

Change a fixture hook and environment-variable name, preserve unrelated comments/settings, reject unknown fields, and show the effective value after precedence resolution. Never insert real secrets into tracked configuration.

## Confidence, unknowns, and evidence

High for documented prompt classification and format difference. No settings were edited.
