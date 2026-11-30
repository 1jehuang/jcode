# `/stats`

Claude commands: /stats
Parity: collision

Claude's current `/stats` is an alias for `/usage` that opens its Stats tab. It belongs to the consolidated usage interface. The current public reference and artifact inventory agree on that alias, so an older standalone-stats description should not determine parity.

Jcode's [productivity handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/productivity.rs:14) accepts `/stats`, `/wrapped`, `/productivity`, and `/productivity report`. It launches local transcript analysis through `jcode_productivity_core::generate`, guards duplicate refreshes, and publishes a report event. This is historical productivity analytics, while `/usage` fetches current provider usage separately.

Parity is a **collision**, with overlapping activity information. Keep Jcode's richer analytics under `/productivity`. If `/stats` is eventually unified with usage, preserve the existing report as an explicit tab or subcommand and document the transition. Do not silently discard historical analytics to imitate an alias.

Acceptance should open `/stats` and `/usage` against a task-owned history fixture, confirm which data each reports, and avoid double-counting resumed or forked messages. A future shared view must distinguish transcript-derived totals from provider limits and costs. No user-history scan was launched here.

Confidence is high for the handler and current alias distinction, not complete metric equivalence. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [artifact inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/01-claude-code-inventory.md), [2.1.332 stats/history fixes](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332).
