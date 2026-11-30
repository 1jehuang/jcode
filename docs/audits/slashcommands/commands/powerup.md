# `/powerup`

Claude commands: /powerup
Parity: missing

Claude describes interactive lessons with animated demos for discovering its features. The current command table does not define a persistence or completion contract, so those details remain unknown.

Jcode has onboarding presentation and [onboarding preview controls](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/tui_lifecycle_runtime.rs:695), plus command help. The preview changes how first-run UI is displayed and is not a lesson engine. No `/powerup` handler was identified in the examined registry/dispatcher.

Parity is **missing**, with related onboarding. A useful import is short feature lessons launched from help, backed by isolated demo state. Prefer examples that cannot submit paid prompts or mutate real projects accidentally.

Acceptance should start, skip, replay, and cancel a lesson, restore the user's draft, and keep demo transcripts out of user history. Check reduced-motion behavior and narrow terminal rendering. No onboarding state was changed here.

Confidence is high for the command gap, limited for Claude lesson internals. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
