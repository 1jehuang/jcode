# Provider authentication and account control (U2 task 6)

A new module, `crates/jcode-base/src/auth/account_control.rs` (188 lines), gives login and account removal typed outcomes. Its tests are in `account_control_tests.rs` (145 lines). One line in `auth/mod.rs` registers the module.

## What it does

- `AccountTarget` names a provider (`Claude` or `OpenAi`) and an account label. A blank label is rejected. Nothing falls back to the active account.
- `remove_local_credential(&target)` removes exactly one stored account and returns a `RemovalReceipt`. The receipt has two separate fields. `local` is `Removed` or `NotFound`. `revocation` is always `Unsupported`, because the code has no provider token revoke endpoint for Anthropic or OpenAI OAuth. The summary text says "token not revoked". The only revoke call in the tree, `subscription_api::revoke_current_key`, is for Jcode subscription keys, not provider tokens, so it is not used.
- `PendingLogin::begin(target, ttl, now)` creates a random state and a deadline. The deadline is capped at `MAX_CALLBACK_TTL` (10 minutes). `complete(state, now, save)` returns `Expired` or `StateMismatch` without calling `save`. It returns `Saved` only after `save` returns Ok, and `SaveFailed` with the error chain otherwise. `cancel()` returns `Cancelled` and touches no store. Both methods take ownership, so one login cannot complete twice or complete after cancel.
- `Saved` includes `stored_account`, the label the store actually wrote. The stores canonicalize labels, so this can differ from the requested label. The first test run caught this.

## Store safety

No new write path was added. Removal calls the existing `claude::remove_account` and `codex::remove_account`. They already hold the store lock (`account_store::lock_store` and the Codex refresh CAS lock) and write with `storage::write_json_secret`, which writes a temporary file and renames it. A failed or cancelled save therefore leaves the old file bytes in place. Each provider has its own file (`auth.json`, `openai-auth.json`), so removing an account from one provider leaves the other provider's file byte for byte unchanged. Within one file, the other accounts are kept but reserialized, so the guarantee there is that the values are equal, not the bytes.

## Tests

Command: `scripts/dev_cargo.sh test --locked -p jcode-base --lib auth::account_control`
Result: 7 passed, 0 failed. All of them run in `AuthTestSandbox` with a temporary `JCODE_HOME` and fixture tokens.

1. Removal keeps the other Claude account, and `openai-auth.json` stays byte for byte the same. The receipt says revocation is unsupported.
2. Removing a missing account reports `NotFound` and leaves `auth.json` unchanged.
3. A blank account label is rejected.
4. Cancelling mid-login leaves the old credential bytes.
5. A failed save returns `SaveFailed`, not success, and the old bytes stay.
6. `Saved` is returned only after a real write, and it carries the stored label.
7. An expired callback, a forged state, and a TTL above the cap never call save.

Architecture check: `python3 -m scripts.architecture.check --only crates/jcode-base/src/auth/account_control.rs --only crates/jcode-base/src/auth/account_control_tests.rs --only crates/jcode-base/src/auth/mod.rs`. The two new files report only "not tracked" errors and the unknown-path errors that follow from it. `auth/mod.rs` reports debt it already had: no Purpose header, more than 500 lines, no per-file record (cohort phase00), and a stale ledger row after the one-line edit.

## Limits

- Not wired into callers yet. The `/login`, `/logout` and `/account` handlers are in `jcode-tui` (`tui/app/auth.rs`), `jcode-app-core` (`server/runtime_special_commands.rs`, `runtime_ssh_accounts.rs`) and `src/cli/account.rs`. Track 10 owns these, so this lane did not edit them. The existing OAuth flows (`oauth.rs`, `oauth_callback_io.rs`) still check state and use a per-read socket timeout. They do not use `PendingLogin` yet.
- Only Claude and OpenAI labeled stores are covered. Copilot, Gemini, Cursor, API-key providers and MCP OAuth are not covered.
- Removal checks whether the account exists and then removes it as two steps. If another process deletes the account in between, the call returns an error rather than `NotFound`. The store is never corrupted.
- `claude::remove_account` may also clear a Claude native-credential preference in `config.toml` through the config transaction service. That behavior is unchanged.
