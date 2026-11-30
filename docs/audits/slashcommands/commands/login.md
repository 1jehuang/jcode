# `/login`

Claude commands: /login
Parity: partial

Claude documents signing in to an Anthropic account. The chosen login method affects plan limits, available models, cloud capabilities, and where feedback goes. A command's registry presence does not prove that a signed-out or third-party-provider session can use every account feature. The 2.1.332 changelog fixes CLI auth success being reported when login could not be saved.

The installed [command objects](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json), original offset 319520995, switch the description between sign-in and switch-account. The enabled predicate checks `DISABLE_LOGIN_COMMAND` and hosted session identity, while hidden state also checks a refused transport state. These static gates explain why a documented command may not appear. Their values were not evaluated.

Jcode's [auth handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/auth_account_commands.rs:22) opens an interactive provider picker. An argument resolves a provider from the catalog, handles automatic API-key login aliases, or reports valid choices. `/auth` is a read-only status route, while `/auth <provider>` can start login. This is a multi-provider flow rather than a single Anthropic identity switch.

Parity is **partial**. Preserve provider selection, but make `/login claude` discoverable for migrating users. Report credential persistence errors separately from browser/OAuth completion. Account selection must identify whether it changes this session's routing or a provider default.

Acceptance should use fake credential stores and OAuth callbacks to test cancellation, invalid provider names, save failure, multiple accounts, and expired tokens. Verify next-request routing without disclosing credentials. No real login or credential change was attempted here.

Confidence is high for routing and documented purpose, medium for full auth lifecycle parity. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [authentication](https://code.claude.com/docs/en/authentication), [2.1.332 auth fix](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332).
