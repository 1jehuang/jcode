# `/fork`

Claude commands: /fork
Parity: partial

Current Claude documentation defines `/fork [prompt]` as copying the conversation into a new background session while keeping the parent active. With a prompt the copy begins work, otherwise it waits. Since 2.1.221 the copy is instructed to create a worktree before edits except when editing in place applies. When agent view is disabled, `/fork` instead starts a forked subagent. This availability branch matters when comparing an older account or UI description.

Installed [command objects](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json), original offsets 320223713 and 320223915, contain two fork variants. One says background agent with full conversation and requires a directive; the other says background session while keeping this one and accepts optional text. Both show an `!Ol()` enabled predicate. Choosing which registration wins requires registry/runtime mode evidence, so this audit does not infer the user's active variant from their shared name.

Jcode's [fork parser](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1243) shares `/split`, stages optional prompt images, and calls [launch_forked_session_local](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:757). The launch clones the session, saves a startup submission, and attempts a new terminal/pane. If no terminal opens it prints a manual resume command. This is a terminal-oriented clone, not evidence of an unattended worker or guaranteed worktree isolation.

Parity is **partial**. Keep `/split` for terminal cloning and define explicit foreground-terminal versus background modes for `/fork`. A background copy needs a durable scheduler, status visibility, error reporting, and clear workspace ownership. Do not claim worktree isolation merely because a prompt asks the copy to create one.

Acceptance should fork with and without text, include an image, simulate terminal launch failure, and verify parent continuity and child provenance. For a new background mode, prove that work starts without attachment, survives client exit, and does not silently edit the parent's tree. Agent-view-disabled Claude behavior remains a separate comparison case.

Confidence is high for the source path and current documentation, not cross-product runtime equivalence. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [fork background sessions](https://code.claude.com/docs/en/agent-view#copy-the-session-with-%2Ffork), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21221).
