# `/desktop`, `/app`

Claude commands: /desktop /app
Parity: Partial handoff

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) says this continues the current session in Claude Code Desktop. Requires macOS or x64 Windows and a Claude subscription. `/app` is the alias. The [Desktop documentation](https://code.claude.com/docs/en/desktop) describes the destination application separately from CLI command availability.

## Jcode equivalent and handler

[`handle_desktop_command`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_desktop.rs:110) saves the local transcript, finds a Desktop binary by override, sibling, PATH, or macOS app paths, then launches detached with [`--single-panel --session=<id>`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_desktop.rs:68). Missing installation reports guidance. Extra arguments are rejected. `/app` is not in this handler. Jcode Desktop is a separate repository, so receiving-side session continuity is not proven here.

## Parity classification

Close CLI intent, unverified receiving-app continuity and alias gap.

## Import recommendation

Keep existing launch behavior, add `/app` if desired, and negotiate supported handoff/version capabilities with Desktop.

## Acceptance scenarios

Open a flushed session in a second window without duplicating history, test a missing binary and launch failure, and verify server-backed session identity remains the same. SSH must not hand a remote-only ID to a laptop app without a supported transport.

## Confidence, unknowns, and evidence

High for launcher implementation, medium for product parity. No app was launched.
