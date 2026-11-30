# `/upgrade`

Claude commands: /upgrade
Parity: missing, platform-specific

Claude opens a plan-upgrade page. When no browser can open it, the command prints the URL above its sign-in prompt, supported since 2.1.323. Enterprise plans do not expose this command in the current reference's availability examples.

Jcode's [hosted/subscribe routes](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/auth_account_commands.rs:93) show Jcode's own subscription pitch and status. The examined registry/dispatcher contains no `/upgrade`. Upgrading Jcode service and upgrading an Anthropic account are different commercial targets.

Parity is **missing/provider-specific**. Offer a clearly labeled billing link for the active provider or Jcode service, based on the selected account. Keep plan eligibility and browser fallback separate from local binary updates.

Acceptance should test supported plans, enterprise/unknown eligibility, no-browser/SSH output, and multiple providers. No payment, plan change, or automatic account switch should happen from merely inspecting the command. No commercial action was taken here.

Confidence is high for the documented purpose and bounded command gap, limited for provider eligibility not queried. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21323).
