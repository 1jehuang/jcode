# `/background`, `/bg`

Claude commands: /background /bg
Parity: Partial architectural overlap

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) and [agent-view guide](https://code.claude.com/docs/en/agent-view) describe detaching the current session while it keeps working, optionally sending a final prompt. `claude agents` monitors it. This preserves session identity, unlike creating a copy with `/fork`. Installed declaration at byte 336305209 has `bg`, optional prompt, and immediate bare invocation.

## Jcode equivalent and handler

Jcode's shared server decouples work from a client, but no `/background` or `/bg` core route appears in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`commands_manual_subagent.rs`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_manual_subagent.rs:5) launches a different worker, not detachment of the same session.

## Parity classification

Architectural overlap, missing explicit detach command and user contract.

## Import recommendation

Add a detach action that verifies the server owns the running turn, prints the resume ID, and defines behavior for local-only mode.

## Acceptance scenarios

Detach mid-task, reattach to the same session, and verify exactly one execution continues. A local-only client must not exit while silently killing work.

## Confidence, unknowns, and evidence

Medium. Installed registration is static evidence in [command-objects.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json). Client shutdown behavior was not exercised.
