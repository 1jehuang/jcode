# `/claude-approvals`

Claude commands: /claude-approvals
Parity: Missing workflow

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) describes a bundled skill to edit, explain, or tune a [Claude Approvals](https://code.claude.com/docs/en/approvals) policy/classifier. Requires 2.1.331 or later and feature-flag fetching. A prompt-loading command does not itself prove a classifier approved any action.

## Jcode equivalent and handler

No core command in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`safety.rs`](/Users/siavash/Projects/jcode/crates/jcode-base/src/safety.rs) and [`gate.rs`](/Users/siavash/Projects/jcode/crates/jcode-command-risk/src/gate.rs) implement Jcode's own approval-related mechanisms. They are not the Claude Approvals policy API.

## Parity classification

Missing product-specific authoring workflow.

## Import recommendation

Offer an explanation and migration report only after defining equivalent Jcode rule semantics. Keep classifier explanation, rule editing, and actual permission decisions separate.

## Acceptance scenarios

Explain a fixture policy with conflicting allow/deny cases, propose a minimal diff, and validate behavior against representative permitted and rejected actions before applying it.

## Confidence, unknowns, and evidence

Medium. Version and documented gates are known. Runtime flag exposure and policy execution remain untested.
