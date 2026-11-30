# `/diff`

Claude commands: /diff
Parity: collision

Claude reviews working-tree changes, including session edits. The installed 2.1.332 registration has presentation-dependent descriptions for a fullscreen diff panel versus uncommitted/per-turn diffs, and a gate tied to an alternative plugin implementation. A single menu description does not establish identical review UI in every renderer.

Jcode's [diff handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:881) cycles a display mode on bare invocation. Arguments set `off`, `inline`, `full`, or `file`, or print status. It controls how edit diffs render rather than opening a working-tree review browser. The code calls `apply_diff_mode`, not a repository status/diff collector.

Parity is a collision with related display functionality. Preserve explicit display-mode subcommands, and add a separate review action or bare-command picker that shows current working-tree changes. Explain untracked files, staged changes, per-turn edits, and external changes separately.

Acceptance should inspect a task-owned repository with staged/unstaged/untracked changes and compare the shown diff to Git. Cycling display modes must not alter files. Remote review must use the server workspace while presentation preferences stay on the client. No repository edit was made for a probe.

Confidence is high for the local handler and current documented purpose. Installed evidence is static: [constructor-and-stubs excerpt](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json:28), original offset 319483480, includes the diff registration. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [review changes](https://code.claude.com/docs/en/interactive-mode#review-changes-with-%2Fdiff), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
