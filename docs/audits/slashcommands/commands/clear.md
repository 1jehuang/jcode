# `/clear`, `/new`, and `/reset`

Claude commands: /clear /new /reset
Parity: partial, collision

Claude documents `/clear [name]` as starting an empty conversation while retaining project memory. A name labels the conversation being left. `/new` and `/reset` are aliases. The old session remains resumable, including through a previous-session entry in rewind during the same process. This is a session transition, not a screen redraw.

Jcode's [clear branch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1691) calls [reset_current_session](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:302). That function closes and saves the old session, clears provider/display messages, queues, active skill and transient state, creates a fresh session with the active model/provider, and changes prompt-history ownership. `/cls` and `/clear-view` instead preserve context. Named clear is not accepted by this branch. `/new` has no equivalent built-in branch in the examined registry. Jcode's [reset parser](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/usage_reset.rs:53) reviews banked usage resets and requires an explicit confirm form to spend one.

Parity is **partial**, with a **collision** on `/reset`. Import `/new` as an explicit fresh-session alias and add `/clear <previous title>` through the existing rename/save machinery. Preserve the usage-reset command and explain the collision in migration help. Never alias `/reset` to clear without a deliberate compatibility mode.

Acceptance should start an isolated session with messages, queued drafts, a model selection, and a title. Clear must leave the old session resumable, create a new ID, drop old provider context, and retain the chosen model. A named clear must title the old session. `/reset` must continue to prepare a quota action without spending it. Check local and connected-remote paths separately.

Confidence is high for the cited Jcode state transitions and documented contract, not runtime parity. Installed 2.1.332 AST findings supplied by the artifact lane identify a local `clear` registration with aliases `reset,new`, noninteractive support, and loader `chunk-b0gmrna3.js`. Registration is static artifact evidence, not execution. See the [artifact inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/01-claude-code-inventory.md) for retained bytes and evidence details.

Sources: [official commands](https://code.claude.com/docs/en/commands#all-commands), [rewind past clear](https://code.claude.com/docs/en/checkpointing#rewind-past-a-cleared-conversation), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332).
