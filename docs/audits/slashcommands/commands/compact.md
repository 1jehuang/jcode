# `/compact`

Claude commands: /compact
Parity: partial

Claude's `/compact [instructions]` summarizes the conversation to free context while continuing the same session. Optional text guides the summary. Memory, rules, and skills have their own retention/reloading rules, so a summary is not proof that every old token disappears. The 2.1.332 changelog records recovery changes for repeated summary cutoffs and failed automatic compaction.

Jcode's [config handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:3238) supports `/compact mode` and session modes `reactive`, `proactive`, and `semantic`. Bare `/compact` checks provider support, gathers materialized provider messages, reports statistics, and calls `force_compact_with`. It applies the summary asynchronously. The examined branch does not pass free-form focus instructions. Providers that manage context differently can refuse manual compaction.

Parity is **partial**. Add a parsed instructions field to the compaction request and summary builder, retaining the existing `mode` grammar. Store enough provenance to distinguish focused summaries from mode changes. Report unsupported provider behavior explicitly rather than passing the command to the model as ordinary prose.

Acceptance should compact a synthetic isolated transcript with a named requirement and tool-call/result pairs. Focus instructions must reach the summary request, the requirement must remain available, pairs must remain valid, and failure must preserve the last good context. Exercise a provider without manual compaction, concurrent compaction, resume after compaction, and remote dispatch. These are proposed checks, not results of this audit.

Confidence is high for local control flow and the current documented contract. Summary quality and provider-specific retention were not exercised. Installed handler execution is not established here. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [what survives compaction](https://code.claude.com/docs/en/context-window#what-survives-compaction), [2.1.332 changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332).
