# `/access`

Claude commands: /access

Parity: conditional

Claude 2.1.332 registers a UI object at binary byte offset **320237317** to view account verification programs. It requires `claude-ai` availability, enables only when `tengu_gentle_sky` is true and `!wt()`, and opens immediately. See the exact declaration in [registry evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json). The program list and resulting panel behavior were not exercised.

A literal search of Jcode's `state_ui_input_helpers.rs`, `commands_dispatch.rs` and `commands.rs` found no `/access`. Jcode's [account command implementation](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/auth_account_commands.rs) is a possible home for account entitlement information, but a login/account selector is not verification-program parity.

Import only if a provider exposes useful verification or entitlement data. Acceptance should distinguish unsupported provider, unauthenticated account, empty membership and an actual program list, and prevent data from a previous account appearing after a switch. Confidence is high for static identity and gating, partial for the product contract. No account state changed.
