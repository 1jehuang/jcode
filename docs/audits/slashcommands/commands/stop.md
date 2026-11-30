# `/stop`

Claude commands: /stop
Parity: Different semantics

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) says this stops an attached background session or the background session receiving a peek reply. Transcript and worktree are retained. `/exit` or left-arrow detaches instead. Installed declarations at bytes 336311957 and 336312113 distinguish interactive and headless background contexts.

## Jcode equivalent and handler

[`handle_cancel_command`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:740) makes `/stop` an alias of `/cancel`, cancelling current work. [`tasks_dialog.rs`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/tasks_dialog.rs:135) separately stops selected shell/worker tasks. Same spelling therefore does not establish Claude's background-session lifecycle semantics.

## Parity classification

Semantic mismatch under the same name.

## Import recommendation

Document cancel-turn versus stop-session explicitly. If background sessions become first-class, resolve `/stop` by context and show the affected session before destructive lifecycle changes.

## Acceptance scenarios

Cancel one foreground turn without terminating sibling workers, stop one background session while preserving its transcript, and distinguish detach from stop on reattachment.

## Confidence, unknowns, and evidence

High for parser and installed declarations in [command-objects.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json). No task was stopped.
