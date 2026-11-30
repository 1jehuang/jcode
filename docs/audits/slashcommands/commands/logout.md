# `/logout`

Claude commands: /logout
Parity: partial

Claude describes signing out of the Anthropic account. Its active authentication method and provider context matter, so a generic sign-out description is insufficient evidence of which external credentials it revokes or removes.

Installed [command objects](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json) register a local-JSX logout at original offset 319521336 with gate `!DISABLE_LOGOUT_COMMAND` and a fleet-host logout callback. This is static evidence of a hosted route and feature switch, not proof of provider-side revocation.

Jcode's [logout parser](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/auth_account_commands.rs:27) opens a provider picker, accepts a provider argument, and has explicit `all` and `*` forms. [Provider logout](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/auth.rs:209) clears all saved Claude accounts for the Claude target and all saved OpenAI accounts for its OAuth target. API-key targets clear their corresponding stored key settings. Some providers only receive manual-removal guidance. The operation invalidates cached auth status.

Parity is **partial**, with materially different target scope. Before importing any alias or compatibility shortcut, show the provider and count of saved accounts affected. Offer account-specific removal through existing account controls rather than implying that `/logout claude` affects only the current account.

Acceptance should use a task-owned credential store with two accounts and several provider keys. Verify provider-only, single-account, all-provider, cancellation, partial failure, and unsupported automated logout. No real sign-out was performed for this report.

Confidence is high for the source-visible removal scope, lower for provider-side token revocation which was not established. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [authentication](https://code.claude.com/docs/en/authentication), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
