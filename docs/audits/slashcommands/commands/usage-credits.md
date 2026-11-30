# `/usage-credits` and former `/extra-usage`

Claude commands: /usage-credits /extra-usage
Parity: missing, platform-specific

Claude opens usage-credit billing settings or lets a Team/Enterprise member without billing access request credits from an administrator. Without a browser it prints the URL, supported since 2.1.205. The reference labels `/extra-usage` as the previous name, not an unconditionally current alias.

Jcode has [subscription status and hosted signup routes](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/auth_account_commands.rs:85), but no `/usage-credits` or `/extra-usage` handler in the examined registry/dispatcher. Jcode subscription status does not establish provider credit purchasing or administrator requests.

Parity is **missing/provider-specific**. Add provider billing links where known and label them as external account actions. Administrator requests need a provider-supported API and explicit send consent, not a guessed email or endpoint. A legacy name can show migration help without promising active alias support.

Acceptance should cover browser availability, SSH URL output, billing-role restrictions, an unknown provider, and cancellation. Opening a menu must not purchase credits or send a request. No billing page or request was opened here.

Confidence is high for official behavior and bounded absence. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [usage credits](https://code.claude.com/docs/en/costs#add-usage-credits-to-your-subscription), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21205).
