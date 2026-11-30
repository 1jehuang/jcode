# `/list-agents`, `/peers`

Claude commands: /list-agents /peers
Parity: Partial discovery capability

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) lists subagents, team members, and messageable sessions with their addressing names. Requires [cross-session messaging availability](https://code.claude.com/docs/en/cross-session-messaging#availability). Team rows and the current session's name require 2.1.239. Installed byte 336304249 declares the alias, local execution, headless support, and an enablement helper.

## Jcode equivalent and handler

No identical built-in route in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). Jcode's [`agents_status.rs`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/agents_status.rs) and swarm tool expose agent status, while `/agents` configures profiles/models. Status membership alone does not prove cross-session message permission.

## Parity classification

Partial discovery capability, missing unified addressing command.

## Import recommendation

Show messageable identities with scope and parent/swarm relationships, separately from profile names and model roles.

## Acceptance scenarios

List a child, sibling, stopped session, and inaccessible session. Only supported recipients should have an address. Stale names must not route a message to another session.

## Confidence, unknowns, and evidence

High for [installed declaration](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json), medium for cross-product discovery parity. No messages were sent outside audit coordination.
