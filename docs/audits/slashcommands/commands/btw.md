# `/btw`

Claude commands: /btw
Parity: collision

Claude asks a side question about the current session without adding it to conversation history. Bare invocation shows the latest side question and earlier answers, or usage if none exists. This is a transient side-answer workflow rather than a durable new conversation.

Jcode's [btw handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1226) requires a question and calls `fork_session_with_prompt_local`. That [fork path](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:757) clones a saved session and opens a new terminal or prints a resume instruction. The parent's provider messages need not grow, but a durable child is created. Bare `/btw` prints usage.

Parity is a collision. Keep terminal forks under `/fork` or an explicit `/btw fork` form. A transient side-question implementation needs a request snapshot, separate temporary response state, and clear rules excluding it from the parent's provider context and saved history.

Acceptance should ask a question while the main turn is running, inspect parent context/history before and after, recall previous side answers, and test side-call failure/cancellation. A transient mode must not create a resumable child. Use task-owned storage and fake provider calls. No side question was submitted here.

Confidence is high for the local handler difference and current documentation, not runtime isolation. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [side questions](https://code.claude.com/docs/en/interactive-mode#side-questions-with-%2Fbtw), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
