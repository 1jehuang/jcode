# `/daemon`

Claude commands: /daemon
Parity: Adjacent daemon administration with different command

## Claude behavior, version, and gates

Installed 2.1.332 byte 336371250 declares an immediate local UI command named `daemon`, described as managing background services and routines, requiring Ink. The [registry candidate union](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json) places it under `registry & group:daemon`. That group gate and declaration do not establish a successful service lifecycle or public availability. It is absent from the current [catalog](https://code.claude.com/docs/en/commands).

## Jcode equivalent and handler

Jcode has real server administration through [`ServerCommand` CLI arguments](/Users/siavash/Projects/jcode/src/cli/args.rs:878) and [`commands/restart.rs`](/Users/siavash/Projects/jcode/src/cli/commands/restart.rs). The slash [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs) has reload/restart-related controls, but no `/daemon` manager. Jcode's shared daemon is central runtime infrastructure, not proof of Claude routine-management parity.

## Parity classification

Adjacent administration capability, missing matching slash UI, Claude behavior partly unknown.

## Import recommendation

Expose status and safe restart diagnostics only for Jcode-owned services. Keep stopping a daemon distinct from detaching one client, since live sessions can be affected.

## Acceptance scenarios

List an isolated daemon's PID/socket/version, distinguish idle from active work, restart without duplicate workers, and require the existing stop policy when terminating sessions. Never test against the user's shared daemon.

## Confidence, unknowns, and evidence

Medium for registration and Jcode CLI capability, low for full Claude handler behavior. No service was started, stopped, or restarted.
