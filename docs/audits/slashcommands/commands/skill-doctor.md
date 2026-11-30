# `/skill-doctor`

Claude commands: /skill-doctor
Parity: Missing diagnostic command

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) describes context cost and usage frequency, available since 2.1.252 with feature-flag fetching. Installed declarations at 320217162 and 320217314 include an immediate UI form and a headless local form.

## Jcode equivalent and handler

[`build_skills_report`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_skills_report.rs:3) lists loaded skills and the active skill. The [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs) does not expose `/skill-doctor`. A list alone does not establish historical invocation counts or token-cost accounting.

## Parity classification

Missing diagnostic command, partial inventory data.

## Import recommendation

Track description cost separately from loaded-body cost and actual use. Offer visibility changes with clear scope, rather than claiming an unused skill is automatically safe to remove.

## Acceptance scenarios

Load a large unused description and a frequently used small skill. Show distinct counts, explain the measurement window, and verify a visibility change updates model and menu exposure.

## Confidence, unknowns, and evidence

High for official and [installed declaration evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json). No personal usage history was read.
