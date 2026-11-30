# `/usage` and `/cost`

Claude commands: /usage /cost
Parity: partial

Current Claude documentation says `/usage` combines session cost, plan usage limits, and activity stats. `/cost` is an alias. `/stats` is also an alias but opens the Stats tab. Plan-limit breakdown requires a subscription, and gateway spend requires a gateway that tracks it. Older descriptions that separate a cost command from usage are not the current contract.

Jcode's [usage handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:3487) records an optional provider filter, opens inline loading, and requests a report. [The async request](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/misc_ui.rs:142) fetches provider usage progressively and publishes progress/results. Cost accounting is separately credential-aware in the same module. No `/cost` built-in handler was identified. Jcode's `/stats` belongs to [productivity analytics](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/productivity.rs:14), covered in its own comparison.

Parity is **partial**, with a missing `/cost` alias. Add a consolidated usage view only if it clearly separates monetary estimates, provider-reported limits, and local activity. A `/cost` alias can select the cost section. Do not substitute local token counts for provider billing or entitlement data.

Acceptance should cover API-key versus subscription routing, several provider accounts, one unavailable endpoint, unknown cost pricing, progressive updates, and filters. Querying usage must not spend a reset. Verify stale and live data labels and check that no credentials appear in reports.

Confidence is high for control flow and current documented alias semantics. Network results and cost accuracy were not measured. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [costs](https://code.claude.com/docs/en/costs#plan-usage-breakdown), [2.1.332 usage improvements](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332).
