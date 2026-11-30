# `/claude-in-chrome`

Claude commands: /claude-in-chrome
Parity: Alternative browser capability

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) classifies this as a bundled skill that asks Claude to perform a browser task. It appears when Chrome integration is enabled, for example `--chrome`, or when Claude can offer installation. The [Chrome requirements](https://code.claude.com/docs/en/chrome#prerequisites) still apply. Loading the skill is prompt execution through model tools, distinct from the `/chrome` configuration panel.

## Jcode equivalent and handler

Jcode can load user skills through [`input.rs`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:3773), and can operate browsers through [`browser.rs`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/browser.rs). No core bundled command with this name appears in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). A locally installed skill is not evidence of a portable built-in guarantee.

## Parity classification

Capability overlap without the bundled workflow or Claude transport contract.

## Import recommendation

Ship a browser-task skill against Jcode's browser API, gated on actual connection capabilities, with an explicit selected tab and browser.

## Acceptance scenarios

Load without a connected browser and produce setup guidance. With an isolated fixture page, read, act, and verify the result in the same selected tab. Loading alone must not perform an action.

## Confidence, unknowns, and evidence

High for documented skill classification. Runtime browser integration was deliberately not exercised.
