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

## U2 task 10: truthful report outcomes (diagnostics worker, 2026-12-01)

What changed:

- New `crates/jcode-app-core/src/tool/feedback/report.rs` (154 lines) adds `ReportOutcome` with six results: `Drafted`, `Sent { receipt }`, `Queued`, `NotSentTelemetryDisabled`, `NotSentEmptyAfterSanitizing` and `SendFailed`. Only `Sent` and `Queued` count as leaving the machine. `submit` sanitizes first, then writes the draft (if a directory is given), then sends through a `ReportSender`. A draft survives a failed send.
- Sanitizing runs the shared redactor and then the same control-character, trim and 2000-character steps as `sanitize_feedback_text`. Those steps are copied because `jcode-app-core` does not depend on `jcode-usage-types`. `record_feedback` still applies the original sanitizer.
- The layer includes only the text the caller passes. It never gathers memory or transcripts.
- The `maintainer_feedback` tool (`tool/feedback.rs`) now goes through `submit`. Before, it said "queued" even when sanitizing left nothing, and `record_feedback` then dropped the text without telling anyone. It now reports that case as not sent. A real send now says "queued; delivery is not confirmed", because the telemetry background queue returns no receipt.
- Three records were added to `architecture/provider-ownership.json`, and headers were rendered.

Tests: `scripts/dev_cargo.sh test --locked -p jcode-app-core --lib feedback` gave 20 passed, 0 failed. Seven of those are new report tests: telemetry disabled, empty after sanitizing, send failure with the draft kept, success with a receipt, queue with no receipt, a secret fixture missing from both the draft and the sent text, and draft-only. They use a temp directory and a fake sender, with no network access.

Limits:

- No production sender returns a receipt yet, so the `Sent` result is reached only in tests. A receipt needs a blocking feedback POST in `jcode-telemetry-core`, which belongs to another owner.
- `record_feedback` still drops the report silently when no telemetry id can be created. The layer cannot see this, and it would report `Queued`.
- Root follow-up: `sanitize_report` now uses `redact_preview_secrets`, which also catches plain `sk-` vendor keys (Anthropic `sk-ant-api03-`, OpenAI `sk-proj-`) and inline `KEY=value` assignments; `plain_vendor_keys_are_redacted` covers it. `redact_secrets` itself is unchanged for persisted tool output.
- The TUI `/feedback` handler (`crates/jcode-tui/src/tui/app/commands.rs:3566`) is left on the old path. It calls `record_feedback` directly and shows "Thanks, recorded your feedback." even when telemetry is disabled or nothing is left after sanitizing, so it can still claim success. Root owns `commands.rs`. The fix is to call `jcode_app_core::tool::feedback::report::submit` with `TelemetryQueueSender` and show `outcome.message()`, if `jcode-tui` can reach `tool::feedback` (today the module is private to `tool`).
- I found no `/bug`, `/doctor` or report-archive handler that sends anything. `auth/doctor.rs` and `login_diagnostics.rs` only produce local text and were not changed.
