# `/bug` and `/share`

Claude commands: /bug /share
Parity: missing

Claude's `/bug [report]`, alias `/share`, opens a report flow with selectable history and a consent screen before sending. First-party authenticated reports go to Anthropic. Third-party-provider or unauthenticated sessions write a local archive under `~/.claude/feedback-bundles/` for manual forwarding. VS Code has its own feedback dialog from 2.1.229. Before 2.1.212 these names were aliases of `/feedback`; current `/feedback` additionally has draft-queue semantics.

Jcode's examined registry and [dispatcher](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:229) do not define `/bug` or `/share`. [Its text feedback path](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:3509) is telemetry, not a shareable transcript bundle. A support mechanism elsewhere should not be assumed to have Claude's consent, attachment, or fallback contract.

Parity is **missing** for these command contracts. Add a local report builder with an attachment preview and a separate explicitly confirmed send action. A no-network archive should be useful independently. Make redaction and transcript selection visible and preserve the report after send failure.

Acceptance should inspect a generated bundle from task-owned sessions, remove secrets and excluded messages, cancel consent without transmission, save offline, and retry a failed send without duplicates. Verify `/share` does not publish a conversation automatically. No report or message was sent here.

Confidence is high for official semantics and bounded command absence. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21212), [VS Code prompt commands](https://code.claude.com/docs/en/vs-code#use-the-prompt-box).
