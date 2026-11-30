# `/permissions`, `/allowed-tools`

Claude commands: /permissions /allowed-tools
Parity: Missing rule editor

## Claude behavior, version, and gates

The [reference](https://code.claude.com/docs/en/commands#all-commands) describes scoped allow, ask, and deny rules, directory management, recent auto-mode denials, and an Auto mode classifier tab when available. `/allowed-tools` is the alias. Desktop users edit settings files for classifier configuration. [Permission precedence](https://code.claude.com/docs/en/permissions) distinguishes whole-tool denies from pattern-scoped denies and documents hook/mod interactions. The 2.1.332 [changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332) adds rejection of malformed rules that would be skipped after restart.

## Jcode equivalent and handler

No matching local rule-editor handler was found in the [dispatch table](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:273), [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs), or `commands.rs`. Its appearance in the SSH unsupported list is a block, not an implementation. Jcode's separate [`jcode-tui-permissions`](/Users/siavash/Projects/jcode/crates/jcode-tui-permissions/src/lib.rs:18) reviews pending requests through [`safety`](/Users/siavash/Projects/jcode/crates/jcode-base/src/safety.rs). That is a different workflow.

## Parity classification

Missing slash rule editor, with adjacent approval infrastructure.

## Import recommendation

Build a scoped editor over Jcode's actual safety model. Do not claim Claude rule compatibility until parsing, persistence, precedence, and enforcement agree.

## Acceptance scenarios

Round-trip allow/ask/deny rules through restart, reject malformed syntax before saving, show the effective source, and test compound shell commands. SSH must never edit laptop policy for a remote session.

## Confidence, unknowns, and evidence

High for the bounded negative dispatch result. This does not claim Jcode lacks permissions. No settings were changed or approval UI opened.
