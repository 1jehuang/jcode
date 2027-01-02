# Continue a conversation from your phone

Mobile transcript sync turns on automatically once this computer is signed in
to a Jcode account with mobile-sync entitlement (`jcode account login`), so the
phone app works without any extra command. The daemon checks the entitlement at
startup and every ten minutes while sync is off. `jcode mobile disable` opts out
permanently on this computer, and `jcode mobile enable` turns it back on. `jcode mobile status` reports the
local setting. Background sync uploads visible conversation text, summarized
tool calls, and truncated tool results. It is not a file or credential backup.

## Keep running on your computer

When mobile sync is enabled and the computer's jcode daemon holds an open
session, the phone can send messages to that same session without transferring
it to Jcode Cloud. The daemon reports live sessions every five seconds. The API
marks a session offline when its presence report is more than 45 seconds old.
A saved synced transcript alone is not evidence that a computer is online.

Each live session's `claim-local` heartbeat can include display-only `context`:
the runtime (`local` or `serverless`), tool execution machine, Git worktree
basename, model, authentication method, and a masked OAuth email. A serverless
session normally runs workspace tools on the submitting computer. A compatible
gateway reports the selected worker when tools switch to another machine, such
as Jcode Cloud. This does not transfer the conversation or change delivery.

A session's masked identity comes only from its effective local OAuth login or
an exact uploaded account matching the gateway's serving receipt or named route.
The daemon never infers a session's identity from the default login. The context
contains no raw email, account label, key, token or workspace path. Missing
context does not prevent delivery.

Once per report, the first available context can also include `account_usage`
for this computer. These are not necessarily the accounts serving that session.
The daemon reuses the desktop's recent OpenAI and Anthropic OAuth usage and
cached provider configuration. It can report masked email, remaining percentages,
reset times, banked resets and a short status. Configured API keys are identified
only by provider and method. Presence never fetches limits or waits for a usage
refresh. The array is capped at 16 accounts, six limits per account and 8 KiB total.

A message starts a normal user turn when the session is idle. During an active
turn it enters the session's user soft-interrupt queue. The existing computer's
provider, working directory, files, credentials, and tools remain in use. The
session's attached desktop windows also receive the resulting activity. Results
reach the phone through ordinary mobile transcript sync, not a direct phone-to-
computer network connection. Neither a cloud VM nor a new session is created.

When the daemon advertises `supports_session_actions: true` on `claim-local`,
you can also hold a live transcript to start a separate session on that computer.
The phone sends only the action and source session ID. The computer chooses the
Git worktree root (or the current directory outside Git), your home directory,
or a fork of the last saved conversation in its current directory. A fork keeps
the conversation settings and an independent copy of its plan. Each action
returns a new session ID without sending a prompt, starting a model turn, or
switching windows. Normal sync includes the new session even before you type.
The source can keep working during creation. A fresh session uses the daemon's
new-session provider defaults. A fork restores the saved model and account
route. With a serverless daemon, each gets its own reverse tool connection to
the selected directory on this computer when you send the first prompt.

For a new home or repository session, the daemon can include `fresh_session`
in the successful action receipt so a compatible relay can show the empty chat
as live before the first sync. It includes the exact working directory used for
sync, the machine, live capabilities and the child's display context, not a
transcript. Forks never use this shortcut. If the daemon cannot confirm the
child is still idle and reportable under the same account and opt-in, it sends
the usual result ID alone. Normal transcript sync and heartbeats continue either way.

`jcode mobile messages off` refuses new phone messages and session actions while
leaving transcript sync enabled. `jcode mobile messages on` allows them again,
and `jcode mobile status` shows the setting. Disabling sync also stops the
listener. Previously accepted messages are not cancelled by turning it off.

If the computer disappears before claiming a message, the queued message fails
after two minutes rather than executing unexpectedly when it returns. A claimed
message is not replayed after a lost response. Command completion means that the
daemon accepted the message, not that the model turn has finished.

The API migration `2026-11-14-mobile-live-local.sql`, compatible desktop daemon,
and compatible mobile app are all required. Until all three are installed,
existing sessions remain available through the separate cloud continuation flow.

### Test laptop session actions without a live account

From the repository root run `justrust test --locked -p jcode-app-core --lib
--no-run`, then run the reported test executable with
`phone_actions_worker_daemon_sync --ignored --nocapture`. This requires Node
with `node:sqlite` and `module.registerHooks`, and `../solosystems-backend`
(or `SOLOSYSTEMS_API_DIR` pointing to its `workers/api` directory). The fixture
uses temporary session storage, in-memory SQLite and loopback servers. It holds
the source agent busy, creates each session, checks sync and presence, then
uses scripted inference to read a different marker in each local directory
through the serverless gateway and checks the synced replies.

### Desktop layout on niri

On Linux under niri, one local reporter per Jcode home maps live TUI clients
across all daemon sockets. It reads niri's tiled positions, using local Jcode
terminal titles only to resolve shared terminal processes. Ambiguous or floating
windows have no reported position. Besides the existing machine and session
IDs, only the numeric workspace, column, row, monitor ordinal and two flags
(window focused, workspace active) are sent. Titles, process IDs, monitor names
and other window details stay local.

This reporter never claims commands or establishes presence. The account API
only accepts positions for fresh local sessions on the same machine. Changes
are checked every five seconds, unchanged reports refresh every 15 seconds,
and positions expire after 45 seconds. Both `jcode mobile disable` and
`jcode mobile messages off` stop reporting.

New daemons start the reporter automatically. To support already-running
older daemons without restarting them, optionally install the same reporter
as a standalone service in a niri systemd user session:

```sh
cargo build --locked -p jcode-base --no-default-features --bin jcode-niri-layout
install -Dm755 target/debug/jcode-niri-layout ~/.local/bin/jcode-niri-layout
install -Dm644 scripts/jcode-niri-layout.service ~/.config/systemd/user/jcode-niri-layout.service
systemctl --user daemon-reload
systemctl --user enable --now jcode-niri-layout.service
```

`jcode-niri-layout --check` prints local counts only. `--verify` also compares
the positions with the signed-in account's live sessions. Neither sends a
layout report. The service and newer daemons share one lock. Remove the
compatibility service with `systemctl --user disable --now jcode-niri-layout.service`
once the daemons have been upgraded.

## Move a copy to Jcode Cloud

In the mobile app, open a synced local conversation and choose **Continue in
cloud**, then send the next instruction. This queues an explicit `transfer`
command and wakes the account's cloud VM. Merely viewing a transcript does not
transfer it or start execution.

The cloud runner downloads every page of the account-scoped synced transcript,
creates a new cloud session, and records the original session ID as its parent.
The original local conversation is left intact, so local and cloud uploads do
not overwrite one another. The mobile command's `result_session_id` identifies
the new cloud conversation for subsequent messages.

Before processing the next instruction, the agent receives a relocation notice
explaining that it is now on a cloud VM. The notice includes the source host and
working directory as metadata, the new workspace, and these limitations:

- Local files, uncommitted changes, credentials, installed tools, and running
  processes are not transferred.
- The synced transcript may have truncated tool results and excludes images,
  hidden reasoning, and provider-native resume state.
- Earlier paths and tool actions belong to the original machine. The agent
  must inspect the VM and locate the project before continuing work.

Historical tool entries are imported as plain text, not executable tool calls.
Historical system entries are not promoted into the VM's system prompt. A new
cloud session uses the cloud runner's current provider configuration rather
than attempting to reuse provider-specific login or session state.

Transfer resumes from the latest successfully synced conversation, not any
unsynced work still on an offline laptop. Enabling sync backfills sessions
modified in the last 14 days, with at most 200 candidate sessions per pass.
This feature requires compatible API, mobile-app, and cloud-runner versions.

## Implementation validation, November 14, 2026

- Full backend suite: 625 passed, one skipped, zero failures after the local
  acknowledgement timeout fix.
- Hosted `justrust check -p jcode-app-core -p jcode-base --tests` passed.
- Hosted `justrust test -p jcode-base mobile_runner::local --lib` passed all six
  loopback-HTTP runner tests.
- Hosted daemon tests passed all six cases, including idle turns, busy-session
  queueing, transient lock recovery, rejected delivery, and headless presence.
- Hosted `justrust test -p jcode-base mobile_ --lib` passed 63 tests with five
  ignored tests. Full CLI checking and opt-out persistence tests also passed.
- The backend HTTP/SQLite plus Rust runner acceptance test passed using a
  synthetic session host. Its executable was compiled on hosted and executed
  locally for Node and sibling-checkout access. No local battery build was used.
- Mobile hosted workspace checking, 15 core sync tests, and all nine live-chat
  GPUI tests passed. Public TestFlight build 1794621085 contains the tested
  application source, commit `6f91b68`.

These automated results are not physical-device iOS acceptance. Production
backend `77039949-c1ed-4d7e-bbcf-ad6b1f80200a` was activated at 02:37 UTC,
November 14. Real mobile composer-API command
`88598cde-2df1-4dba-a6e3-b9cde7595e8d` reached the same normal local session,
completed as local, and its exact reply appeared in daemon history and the
ordinary synced transcript by 02:39:44 UTC, without cloud transfer. The updated
desktop was gracefully activated with running sessions preserved. See
`LIVE_LOCAL_PRODUCTION_ACCEPTANCE.md` and the backend's
`MOBILE_LIVE_LOCAL_ROLLOUT_2026_11_14.md` for receipts and cleanup details.
