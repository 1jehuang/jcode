# `/low-priority`

Claude commands: /low-priority

Parity: conditional

The hidden local object at byte offset **320239365** uses symbolic name `ZQe`, resolved to `low-priority`. It describes continuing at lower priority after the five-hour limit, then stopping that mode when run again. It requires `It()&&(a1()||Tgn())`, does not support noninteractive invocation, and loads `chunk-b7z23mk2.js`. See [registry evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json). The server scheduling behavior was not tested.

The bounded Jcode registry/dispatcher search found no `/low-priority`. Jcode's [provider usage reset workflow](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/usage_reset.rs:11) can review reset availability, but resetting an entitlement does not implement a lower-priority service mode.

Import as a provider capability only when the provider offers it. Acceptance should show eligibility, service mode, how to leave it, and whether a retry actually used that mode. Account changes and rejected transitions must clear stale status. Confidence is high for the declaration, low for uninspected server effects. No priority or usage entitlement changed.
