# `/rate-limit-options`

Claude commands: /rate-limit-options
Parity: missing, partial

Claude shows subscription recovery choices: wait and continue automatically, add usage credits, or upgrade. The wait-and-continue rows require 2.1.234. It can open automatically at the user's terminal after a limit, and requires a claude.ai subscription.

Jcode has [usage-limit recovery](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/usage_limit_notice.rs:18) and a separate [banked reset command](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/usage_reset.rs:304). No `/rate-limit-options` handler was identified in the examined registry/dispatcher. Spending a banked reset is not equivalent to waiting for a reset.

Parity is **missing menu, partial underlying recovery**. Build a provider-specific recovery chooser over existing watcher, account switching, and subscription links. Keep wait, paid credits, and irreversible quota-reset actions distinct with their actual account targets.

Acceptance should simulate a future reset, a reset already passed, unavailable billing options, provider outage, and user cancellation. Automatic continuation must use the intended pending prompt exactly once. A menu query must never spend a reset. No quota action was run here.

Confidence is high for documented scope and source-visible recovery routes, medium for end-to-end scheduling. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [wait for a limit](https://code.claude.com/docs/en/interactive-mode#wait-for-a-usage-limit-to-reset), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21234).
