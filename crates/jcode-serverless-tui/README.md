# Dashboard binary updates

On Linux, the interactive dashboard checks its launch path once per second. Install a complete executable by atomic rename, or atomically retarget its launcher symlink. Updating a gateway or changing a timestamp does not restart the dashboard. Do not overwrite a running executable in place.

On replacement the dashboard leaves raw mode and the alternate screen, then executes the new image in the same PID and terminal with the original arguments and environment. Card focus, selected tabs, cursors and zoom are carried across. A missing path is ignored. If exec fails, the old dashboard resumes and will not retry that inode. Install another replacement to retry. Dump mode and non-Linux systems do not watch for updates.

## Responsiveness and refreshes

The interactive dashboard accepts keys while the first status request is pending. Status polls run independently of EC2 checks. A failed poll keeps the last good rows and marks them **Stale**. History fetches its list only when visible. Press `r` for a refresh. Repeated requests are coalesced.

While **Loading session** is shown, `Esc` or moving the selection cancels opening the viewer. An in-flight read may still finish, but it will not open the cancelled session. `q` quits without waiting for the read. `--demo` needs no gateway or AWS access.

The dashboard reuses connections for status, History and replay. A large status snapshot can take up to 60 seconds to transfer as long as each network read makes progress within 8 seconds. The poller waits one second after each result before its next automatic request. HTTPS gateways must present a certificate trusted by the platform. Use the final gateway URL, not a redirect. Local HTTP requests bypass proxies.

To measure frame and refresh costs offline with 500 workers, 5,000 historical sessions and 10,000 onboarding events, run:

```sh
justrust test --locked --profile selfdev -p jcode-serverless-tui large_dashboard_ -- --ignored --nocapture --test-threads=1
```

The frame benchmark reports median and p95 times to acquire a snapshot and redraw a 220×60 test terminal. Cold frames repaint every visible row. Warm frames reuse painted rows while scrolling, moving the cursor or animating the spinner. The refresh benchmark times JSON decoding, indexing and retirement separately. Neither benchmark includes network or terminal I/O.

## Sessions card

### Track verified fixes

Press **!** for **Errors**, newest first. The counters cover the last 24 hours,
the list covers all ages, and both use only the latest recorded error per
session. This is a review queue, not the total number of failed requests.
Enter opens the session replay. Press **!** again to return to Sessions.

In the compact Sessions column, **!** means open, **✓** resolved, **Stop** an
explicit cancellation, **?** untracked (old gateway or unavailable resolution
store). A dash means no recorded error. Select a row for the occurrence ID
and, if resolved, the fix reference and when it was recorded.

**Earlier** (compact **~**) means a later reply was saved in that session.
The closed-session status returns to gray. The original error, any no-replay
warning and its review status remain visible. A later reply does not prove
that earlier work finished or that the bug is fixed. Older gateways may not
report this signal. Only a new error replaces the previous occurrence.

For hosted failures the preview names the cause before the repeated turn
markers. A suffix `?` means the result is unknown, and `×` means the turn
must not be replayed. For example, `worker?` means the connection was lost
before the worker returned a result. Check the original workspace before
continuing. Select the row or use `--errors` to read the recorded reason.

Open errors are colored by **likely responsibility**, not severity. The Errors
list also names the category when there is room:

- **Red · Jcode**: investigate our handling first, for example a missing tool
  receipt, a session storage failure or a vault routing mismatch.
- **Amber · Unclear**: shared or insufficient evidence, including disconnects,
  local limits, account cooldowns and unfamiliar errors.
- **Green · External**: explicit provider usage limits, insufficient provider
  funds or a provider's explicit credential or organization-policy rejection.

A green **Open** error is still a failed request. Colors do not change counts,
CLI filters, replay safety or resolution notes. A provider limit can surface
as 409 or 502 after work has begun. A 429 alone is not proof of a provider
limit, and an unknown tool outcome always takes precedence over limit text.

After verifying a fix in production, select the occurrence in Errors, press
**R**, enter a short commit or verification note and press **Ctrl+S**. Escape
cancels. To undo it press **R**, type `reopen`, then **Ctrl+S**. Do not paste
credentials, prompts, or personal data. Use a single line of at most 160 UTF-8
bytes. The note is visible to all gateway admins. Demo is read-only.

For the same operations from a terminal:

```sh
dash() { jcode-serverless-tui --gateway https://runtime.jcode.sh "$@"; }
dash --open-errors
dash --errors
dash --resolve-error OCCURRENCE --fix 'abc1234 verified on the production canary'
dash --reopen-error OCCURRENCE
```

Use the unique occurrence ID printed by the listing. Administration requires
the configured admin token and HTTPS or loopback. A stale ID or competing
change is rejected. If a write is interrupted, read status before retrying.
Resolution notes live outside tenant data in the gateway's private
`gateway-error-resolutions.json`. A fix never deletes the original failure,
authorizes a retry or changes the outcome of a command. A successful turn
does not mark a bug fixed. A repeat gets a new ID and is open again, even if
the session, second and text are identical.

### Reading the columns

`LAST ERROR` has reserved space on each row, even when the selection is elsewhere. It shows elapsed time and a message preview, or `-` if no error was reported. Select the session for a longer preview below the table. Compact headers such as `STATUS`, `EMAIL`, `PROMPT` and `PLAN` leave space for the error. `Idle ≥20s` means the available history only establishes a lower bound.

`TOKENS` uses `12K↑ 840↓` for 12,000 input and 840 output tokens. Input is cyan, output is violet, and measured API estimates are gold. Missing values stay gray. K, M and B mean thousand, million and billion. Older records with only a combined measurement show `total`, never an invented split. Prompt counts in `LAST PROMPT` are red under 10, yellow under 50, green at 50 or more. `TOKENS` and `API EST $` are session totals through the last completed turn. The dollar amount estimates API-equivalent cost in USD, not an invoice, subscription charge, or AWS hosting cost. `MODEL/PROVIDER` (model first) identifies the last completed turn's route, even if earlier turns used another model. Older gateways can supply the last observed provider without a model or usage totals. A dash means unavailable, not zero. At 102 columns the table keeps email, paired versions, tokens, the API estimate, model, provider, prompt, plan and last error. Smaller windows drop optional fields before the error preview.

`LAST PROMPT` is a single-line preview. A dash means the gateway did not provide a preview for that session.

`LAST PROMPT` is a single-line preview. A dash means the gateway did not provide a preview for that session. On small terminals the directory and then the email column are hidden to keep the prompt and route visible.

## Historical billing in Runtime → Cost

To opt into Cost Explorer API requests (standard API charges may apply), set all four `JCODE_SERVERLESS_BILLING_` environment variables: `ACCOUNT` (12-digit linked account), `TAG_KEY` and `TAG_VALUE` (exact, case-sensitive, unique deployment allocation tag), and `START` (known service inception, `YYYY-MM-DD`). The dashboard uses existing AWS CLI credentials and `ce:GetCostAndUsage`. It never enables billing features or retries without filters.

The actual subtotal spans consecutive non-estimated reporting periods from START. Trailing provisional periods are shown separately, never as billed. The end date is exclusive in UTC. Missing access, a missing monthly tag group, incomplete coverage or unavailable retention yields no total. Even a complete report only includes allocated costs: tags must have been active and applied throughout the deployment. Missing or reused tags, shared resources, credits and untagged charges can prevent reconciliation to an invoice. No infrastructure-wide lifetime amount is inferred. Results and failures are cached for 24 hours per interactive process. Restarting a configured dashboard requests fresh data. Demo and dump make no billing calls.

The header's `Runtime` identifies the gateway answering the status request. The session column `RUNTIME/CLIENT` pairs the gateway that accepted its last turn with the submitting client version, in that order (for example, `1.4.0/1.5.0`). Either half can independently be `-`. Only semantic versions are displayed. A legacy record containing only a commit hash shows `-` for that side. `PLAN TITLE` is the session plan title when supplied, not a summary inferred from the prompt. These values are diagnostic metadata, never proof of identity or authorization. Missing or unreported values show `-`. The version and plan columns appear when there is room alongside usage and errors. `CPU% RAM DISK` shows the session's executor CPU as a share of host vCPU over the last 10s window, peak heap for the current or last turn, and session file size. It is partial attribution: shared RSS, I/O waits and remote workers are not assignable to a session.

`RUNTIME` shows `serverless` for gateway sessions, independently of where tools execute. The `EXEC ENV` column labels the last observed selected worker `[local]` when it belongs to the submitting client, or `[remote]` when it belongs to another environment. If locality is unknown, the dashboard shows just the worker name. `-` means no named worker was reported.

Session status: working is green, idle is yellow, connected with unknown activity is cyan, and offline with unknown close time is red. Closed is gray unless it has an open or untracked error (same color as `LAST ERROR`) or accepted prompts without any recorded reply or error (red).

Usage is greener when higher: tokens are red under 100K input or 2K output, yellow under 1M / 20K, green above. API cost is red under $0.10, yellow under $1, green above. Dashboard colors: OpenAI, Anthropic, and Google routes are green, other login catalog providers are yellow, and custom endpoints are red. Hours left are red at or below 20%, yellow through 50%, and green above 50%. Free subscriptions are yellow, recognized paid tiers green, and other plan labels purple. The last prompt starts with its per-session submission number when known: `1>` through `9>` green, `10>` through `49>` yellow, and `50>` onward red. Older gateways still show the preview without a number. Missing values stay muted; prompt and error text remain readable without relying on color.


Press `e` for Environments: local OS comes from the submitting client, while the executor is the last named online execution target observed at successful turn completion, not proof that a tool ran there. Unreported values remain unknown. Each half of `RUNTIME/CLIENT` is colored against the stable release observed at turn acceptance: green for equal, violet for newer, amber for behind, red for an older major, and gray without a usable baseline.

Press `u` for Accounts. Remaining/total hours and subscription come from the tenant's current monthly quota and verified subscription, not the session plan title. The EC2 hourly estimate is a partial allocation of host compute cost by observed tenant CPU time. It is not a cumulative bill and does not attribute shared RAM, disk or remote worker costs.

## Viewing a session

Press Enter on a row in Sessions, Accounts, Environments or History to open that session in the read-only `jcode replay` TUI. Quit the replay with `q` to return to the dashboard. Numbered inputs include commands sent as chat and repeated attempts. A failed turn shows a red `✗` with the gateway time (UTC), status, provider when available, and error detail. A session can be replayed even if it never received a reply.

Foreground sessions open at the account router. Press `End` to follow the latest messages or `Home` to return to the header. The router shows anonymous accounts recorded for the session. If those records are missing, it labels the tenant's current vault separately or says accounts were not reported. The monthly bar shows the tenant's current runtime allowance, not a provider limit. This reconstructed header is independent of what the original client reported seeing.

`Seen` in Sessions and `Client display only` in History identify a reported display without implying a live connection or a successful turn. The dashboard follows the selected session every two seconds while replay is open, including before the first message and between turns. `BG` or `Background` marks a recognized memory-extraction worker. These rows follow ordinary sessions. Opening one can show chat reconstructed from its captured text, not a second conversation or a reply from the worker.

With feature telemetry enabled, a compatible client can report its last displayed surface, terminal dimensions and startup header state. The last frame and whether the header was ever observed are separate facts. An unavailable report means unknown, not hidden. `Client command` and `Client choice` rows show timestamped, committed actions from this bounded history. The report includes registered command names, guided choices, and markers for model selection or shell use, not command arguments, shell text, typed input, or screen contents. Replay never executes these actions.

The dashboard reads the selected tenant and session's admin-only `/v1/admin/session/<tenant>/<session>` and `/v1/admin/turns/<tenant>/<session>` records. Where full inputs are missing, it uses available onboarding and last-prompt previews. The ledger itself contains no prompt text. A clipped preview may be all that remains, and an error can appear without its input. Common pasted credentials (`jck_live_`, `sk-`, `ghp_`, `AKIA` and similar) are masked before the file is written. The temporary copy is private to the user and deleted when replay exits.

## Onboarding dashboard

`jcode-onboarding-tui` is the same binary launched under an onboarding name (or `jcode-serverless-tui --onboarding`). `scripts/update_serverless_dashboard.sh` installs it as a symlink, and `jcode-onboarding-dashboard.desktop` launches it. It shows only onboarding: people on the left (stuck first, then logged in with no prompt, then done), the selected person's full timeline on the right. `h/l` filters by state and `j/k` moves. Enter on a person prefers their latest foreground onboarding session. To inspect an earlier failure or a background worker, press Tab, highlight its timeline event with `j/k`, then press Enter. Events without a session do not open a replay. It skips the AWS host, billing and history pollers.

## Sandbox dashboard

Run `scripts/update_serverless_dashboard.sh` to install the shared binary, `jcode-sandbox-tui` symlink and **Jcode Sandbox Dashboard** desktop entry. The installer writes the symlink's absolute path into `TryExec` and `Exec` so launchers can find it even with a minimal `PATH`. Kitty (`/usr/bin/kitty`) prepends `~/.local/bin` to the dashboard's inherited `PATH` for `aws`. The default install uses `~/.local/bin` and the XDG applications directory. A custom `JCODE_DASHBOARD_BIN_DIR` stages only binaries unless `JCODE_DASHBOARD_APPLICATIONS_DIR` is also set.

```sh
jcode-sandbox-tui                       # live, read-only
jcode-serverless-tui --sandbox --dump   # one plain-text frame
jcode-sandbox-tui --demo --dump 80x20   # offline sample
```

The live view uses the AWS CLI's existing access to `ecs:ListTasks` and `ecs:DescribeTasks` for `jcode-execution` in `us-east-1`. It never starts, contacts or stops a guest. Only lifecycle metadata is projected, not task overrides, addresses, logs or free-form error messages. It does not read gateway credentials or poll the runtime, EC2, billing or session history. Demo makes no requests.

`j/k` or arrows select a task. `h/l` or Tab cycle All, Live and Stopped. Enter or `z` expands details. `r` refreshes between automatic reads (10 seconds after the last read finishes). `q` quits. A failed read marks the last good frame stale and freezes its timers. Without any successful read the view is offline. A failed live dump exits nonzero.

**Cold** means ECS reported no live task. Stopped rows cover only the recent tasks ECS still lists, not a permanent history. **Warm** means ECS reports RUNNING, not that a relay is ready or a user is active. Age is time since task creation. Runtime runs from ECS start until stop or now. `~LEFT` estimates the guest's four-hour hard limit from the ECS start time. The guest can exit earlier. ECS has no idle clock or turn heartbeats. Timestamps are UTC and `-` means unavailable or not applicable.
