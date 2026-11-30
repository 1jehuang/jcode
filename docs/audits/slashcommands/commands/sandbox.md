# `/sandbox`

Claude commands: /sandbox
Parity: Missing local sandbox command

## Claude behavior, version, and gates

The [sandbox guide](https://code.claude.com/docs/en/sandboxing) documents an OS-enforced shell boundary on macOS, Linux, and WSL2, not native Windows. macOS uses Seatbelt. Linux and WSL2 require bubblewrap and socat. The panel exposes mode, unsandboxed overrides, resolved configuration, and dependency diagnostics. Shell children inherit the boundary. File tools, MCP servers, hooks, helpers, and mods run outside it. Sandbox mode is off by default. Unsupported startup falls back to unsandboxed execution unless `sandbox.failIfUnavailable` requires failure.

## Jcode equivalent and handler

No `/sandbox` route was found in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs) or [dispatcher](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs). [`jcode-command-risk`](/Users/siavash/Projects/jcode/crates/jcode-command-risk/src/lib.rs:29) explicitly calls its analysis defense in depth, not a sandbox. Provider-hosted sandbox concepts and QuickJS isolation do not establish local shell filesystem/network containment.

## Parity classification

Missing local command and unestablished equivalent OS boundary.

## Import recommendation

Treat this as a security subsystem project. Add explicit capability detection and fail-closed configuration before a toggle. Publish exactly which subprocesses remain outside the boundary.

## Acceptance scenarios

In an isolated test home, deny writes outside approved roots and direct network egress, verify shell children inherit restrictions, test missing dependencies, and verify the selected fail-open or fail-closed behavior. Separately test unsandboxed retry consent.

## Confidence, unknowns, and evidence

High for documented Claude scope and absent slash route. No containment probe was run, so repository-wide OS containment is not conclusively excluded.
