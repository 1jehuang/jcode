# `/branch`

Claude commands: /branch
Parity: missing

Claude's `/branch [name]` clones the current conversation and switches the current terminal into the branch. The original remains available through `/resume`. It differs from `/fork`, which keeps the parent active and creates background work.

Jcode already has [session cloning and fork launch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:757), but that launch opens another terminal or prints a manual resume command. The examined registry and shared dispatcher have no `/branch` entry. Reusing `/fork` without changing the ownership transition would not implement this command.

Parity is **missing** at the command level. Reuse the session clone routine, then activate the new session in the current client with the same restoration path as resume. Accept an optional title. Preserve model/provider routing, compaction state, and the parent's independent history.

Acceptance should branch a compacted transcript, send one prompt in the child, then resume the parent. Parent messages and title must remain unchanged, child IDs must differ, and queued drafts must have an explicit ownership rule. A failed switch must leave a recoverable child and an intact parent. Test this on an isolated session store.

Confidence is high for the documented distinction and source-visible fork behavior. Child persistence and switching are not runtime-tested here. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [branch a session](https://code.claude.com/docs/en/sessions#branch-a-session), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
