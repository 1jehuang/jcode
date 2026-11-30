# /commit

Claude commands: /commit
Parity: Existing command with workflow differences

## Claude contract and gates

This command is established by installed bundled static evidence, not by the current public command table. The 2.1.332 factory at absolute byte 326296261 registers `name:EHo`, mapped to commit in the shared constants chunk. It gathers status, staged/unstaged diff, branch and recent messages, then applies staging, attribution and message rules. It accepts optional guidance, is user-invocable and gates on `$e()`. The adjacent `$e` gate reads cached `tengu_cinder_relay` state and a session override. Actual account outcome was not evaluated.

## Installed handler corroboration

The prompt builder `Oi` near byte 326292000 includes read-only git context and an explicit git safety protocol: do not change git config, do not skip hooks or use destructive commands without a user request, never force-push main/master, and create new commits rather than amending unless explicitly requested. The factory passes constrained allowed-tool permission layers into `OXe`. [Retained bundled wrapper](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json:43) independently establishes prompt registration semantics. This was static analysis, not a commit execution.

## Jcode implementation and bounded comparison

[Dispatch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1610) recognizes exact `/commit`. [Commit prompt](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:2019) inspects git state, groups coherent files/hunks, preserves unrelated work, validates and reports created commits. It permits amendment when clearly necessary, which is looser than the observed Claude protocol. [Commit-push prompt](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:2023) is a distinct workflow. Positive dispatch and prompt evidence establish a real existing command, but no claim is made that prompt text is an enforced security boundary.

## Import recommendation and acceptance scenarios

Tighten the original Jcode commit recipe to require explicit authorization for amendment and keep staging scoped. Support optional guidance through an explicit parser if desired. Retain configured user identity and repository hooks.

- Unrelated staged and unstaged edits remain preserved.
- A failing hook leaves a visible failure and no false success report.
- `/commit` does not push. Amendment requires an explicit user request.

## Unknowns

No commit was made. Claude prompt permission enforcement and Jcode live commit outcomes were not tested. Current public-table omission does not disprove packaged availability. See [shared artifact identity](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md).
