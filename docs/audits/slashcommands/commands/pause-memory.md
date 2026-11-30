# `/pause-memory`, `/memory-pause`, `/toggle-memory`

Claude commands: /pause-memory /memory-pause /toggle-memory
Parity: Disabled installed command with partial Jcode equivalent

## Claude behavior, version, and gates

Installed 2.1.332 declares this local command at original byte 319485049, with aliases, headless support, and a loader. Its `isEnabled:()=>!1` is an explicit false value. The dynamic description distinguishes pausing local auto memory alone from pausing account and local memory together. These descriptions establish intended wording, not execution in the audited build. The public [command catalog](https://code.claude.com/docs/en/commands) does not list it.

## Jcode equivalent and handler

[`/memory on|off|status`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1801) controls Jcode session memory. The [connected implementation](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/key_handling.rs:1131) has the same toggle/status behavior. It does not establish a separate account-memory pause service.

## Parity classification

Disabled installed candidate, with partial capability overlap. It must not count as a currently available Claude command merely because its object is in the binary or candidate registry.

## Import recommendation

Keep Jcode's explicit on/off/status forms. Consider compatibility aliases only if their memory scope is explained, and do not imply account-memory control.

## Acceptance scenarios

Verify the installed enablement filter excludes the false-gated declaration. For Jcode, turn session memory off and back on without deleting stored memories or changing global defaults. Check resume behavior independently.

## Confidence, unknowns, and evidence

High for the literal false gate and aliases in [command-objects.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json), corroborated by [registry-members.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json). The loaded handler was not executed. No memory settings changed.
