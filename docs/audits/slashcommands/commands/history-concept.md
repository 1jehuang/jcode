# History navigation, not an established `/history` command

Claude commands: /history
Parity: concept

The current official Claude command catalog does not list `/history`. Its interactive documentation describes Up/Down and Ctrl+P/Ctrl+N prompt history, plus Ctrl+R reverse search. Conversation recovery is `/resume`; checkpoint recovery is `/rewind`. An artifact-only hidden command, if recovered separately, must be identified as such rather than inferred from the keyboard feature.

Jcode activates session-owned prompt history during [fresh-session reset](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:341). Its session picker and rewind commands cover different histories. The examined built-in registry does not establish `/history` either. Prompt drafts, persisted session transcripts, and undo checkpoints must not be collapsed into one parity claim.

Classification is **different-name/concept**, not a missing current Claude built-in. A useful import is searchable prompt history with clear session/global scope, while leaving `/resume` and `/rewind` distinct. Only introduce `/history` if Jcode intentionally defines a new command contract.

Acceptance should search repeated prompts, multiline drafts, and session transitions without submitting a recalled command. Clearing a session must not accidentally navigate the wrong session's prompts. Reverse search should preserve cursor and draft recovery. Runtime history behavior was not exercised in this audit.

Confidence is high for the bounded official-catalog observation, not proof of absence from every gated artifact registry. Sources: [official commands](https://code.claude.com/docs/en/commands#all-commands), [interactive keyboard controls](https://code.claude.com/docs/en/interactive-mode#general-controls), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332), which records Ctrl+R picker fixes.
