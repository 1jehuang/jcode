# `/passes`

Claude commands: /passes
Parity: missing, platform-specific

Claude offers eligible accounts a free week of Claude Code to share with friends. The command is account-gated. The official one-line description does not specify redemption limits or an API contract, so those remain unknown.

Installed [command objects](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json), original offset 320222945, hide the command unless eligibility and a cache are both present. A separate predicate changes the description to include earning usage credits. That additional promotional wording is artifact evidence, not a verified entitlement on this account.

No referral-pass handler was found in Jcode's examined [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs:1) and [dispatcher](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:229). Generic subscription controls are not equivalent to a provider-issued pass.

Parity is **missing/provider-specific**. Do not imitate an entitlement that Jcode cannot issue. A future referral feature needs a supported backend with eligibility and expiry data. A migration hint can link to the provider account page instead.

Acceptance should use a mock entitlement backend for eligible/ineligible/expired states, avoid leaking referral tokens in logs, and require user action before sharing externally. This audit queried no entitlement and shared no pass.

Confidence is high for documented gating and bounded absence, low for unpublicized pass mechanics. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
