# `/ide`

Claude commands: /ide
Parity: Missing command

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) describes managing IDE integrations and showing status. The [VS Code guide](https://code.claude.com/docs/en/vs-code) and [JetBrains guide](https://code.claude.com/docs/en/jetbrains) describe different extension environments. Having a CLI inside an IDE terminal does not alone establish an extension connection.

## Jcode equivalent and handler

No built-in `/ide` route in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs) or [dispatcher](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs). Jcode has an [`ACP` implementation](/Users/siavash/Projects/jcode/src/cli/acp.rs:2005) with its own restricted model/models/effort slash parser. That protocol is useful integration infrastructure, but it is not an IDE selection/status command.

## Parity classification

Missing command, adjacent editor protocol support.

## Import recommendation

Expose connected editor identity, capabilities, workspace, and reconnect diagnostics. Keep ACP and extension-specific transports distinct.

## Acceptance scenarios

Show no-editor status, attach two editors and select the intended workspace, disconnect one without losing the session, and verify selection/diff capabilities reflect the actual client.

## Confidence, unknowns, and evidence

Medium. The bounded command search and ACP parser were inspected, but no IDE was opened and extension behavior was not exercised.
