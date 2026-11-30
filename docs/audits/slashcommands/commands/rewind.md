# `/rewind`, `/checkpoint`, and `/undo`

Claude commands: /rewind /checkpoint /undo
Parity: partial

Claude documents restore-code, restore-conversation, restore-both, summarize-from-here, and summarize-up-to-here actions. `/checkpoint` and `/undo` are aliases. Checkpoints track eligible file edits with retention limits. Shell-only edits, subagent changes, links, and external edits have documented caveats. Summaries keep the session and do not restore files. A previous cleared conversation can be offered in the same process.

Jcode's [rewind command branches](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1911) open a dialog, accept numbered conversation targets, and expose `/rewind undo`. [Application logic](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/rewind.rs:126) blocks restoring during active work, applies a checkpoint mode, reconciles conversation state, and resets the provider after truncation. [RewindMode](/Users/siavash/Projects/jcode/crates/jcode-session-types/src/rewind.rs:6) defines conversation-and-files, conversation-only, and files-only modes. It does not define either summarize action. Jcode's undo is a restoration of a previous rewind snapshot, while Claude's `/undo` opens rewind.

Parity is **partial**, with a naming trap around undo. Import selected-range summaries as new explicit actions. Add aliases only if their behavior remains unambiguous beside `/rewind undo`. Preserve tracked-file limitations and provider-reset failures in the UI.

Acceptance should use isolated files and sessions to test all restore modes, partial file restore failure, resume, provider reset failure, undo, and queued-draft preservation. New summarize actions must preserve the selected untouched range, tool pairing, original transcript access, and file contents. Do not use this audit's user workspace as a rollback fixture.

Confidence is high for the source-visible mode gap and documented options. File snapshot coverage and every remote path were not runtime-tested. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [checkpointing and limitations](https://code.claude.com/docs/en/checkpointing#limitations), [2.1.332 rewind fix](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332).
