# Serverless Jcode

Status: the shared gateway and worker protocol are implemented. The December 2026
[elastic Linux sandbox canary](elastic-linux-sandbox.md) runs conventional Linux
workers on demand on a single trusted Docker host. It is not a production pool or
a migration of existing customers. The November measurements and AWS microVM
design below give historical context and the direction for the managed service.

If a laptop goes offline, see [Keeping the original serverless chat](SERVERLESS_CONTINUITY.md)
for phone follow-ups, workspace loss, uncertain writes and desktop recovery.

## Switching providers on a desktop

In a desktop serverless chat, use `/login` and then `/model` to choose the new
provider. The picker combines the uploaded OpenAI and Anthropic accounts with
the desktop's local provider catalog. Login updates the catalog in other open
chats too, but does not change their selections. You can switch back to a
specific saved account without starting a new chat.

Native turns use the hosted vault. For a desktop provider such as Grok Build
or a private OpenAI-compatible endpoint, the gateway delegates inference to
the connected desktop for that turn. The provider credentials stay there.
The desktop must stay connected, and a missing saved endpoint cannot silently
fall back to a native account with the same model name. Mobile and read-only
relays do not acquire desktop logins.

## Choosing an execution environment

The agent runs on the serverless gateway, with or without a workspace. Opening
a chat, reading history, listing environments, or attempting a workspace tool
**never provisions a sandbox**. In a native session, keep using the connected
laptop unless the user asks for isolation. In a standalone mobile Cloud chat,
use a sandbox for workspace tasks unless the user asks to use their computer.
If the requested computer is unavailable, say so. Do not substitute a guest.

| `env` tool arguments | Effect |
| --- | --- |
| `action=list` | Show available environments and the current selection. |
| `action=status` | Check recent Jcode link quality and CPU, RAM and disk headroom on all visible environments, without selecting one. |
| `action=status name=xps14` | Check only this exact listing. Use `owner:laptop` for an owner device in a native chat, or `sandbox` for an attached guest. |
| `action=sandbox operation=status` | Check this chat's sandbox without starting it or extending its idle timer. |
| `action=sandbox` | Connect or reuse the account sandbox and select it. `operation=connect` is the default. |
| `action=sandbox operation=release` | Disconnect this chat's idle channel. Refuse while work is pending. Other chats keep their channels. |
| `action=switch name=xps14` | Select a connected computer by its listed name. |
| `action=wait name=xps14` | Wait for a connection. This does not change the selection. |

Call `env` separately to change environments, then check the result before
running workspace tools. No files or checkout are copied. In a native chat,
a selected sandbox stays selected across turns and reconnects, even if
admission fails, access expires, or the channel closes. Workspace tools then
fail without running on the laptop or gateway. Explicitly reconnect or switch
to a device. Retry only calls known not to have run, never a command with an
unknown outcome.

### Reading environment health

`env action=status` never starts compute, switches workspaces, runs a shell,
records a visit or extends a sandbox's idle deadline. The worker, not the
gateway, measures its own resources on request. A Linux computer reports a
short CPU utilization sample, logical CPUs, 1/5/15-minute load averages,
available and total RAM, and available and total space on the filesystem
holding its starting directory. Missing readings are not treated as zero.

The Jcode link is the **application round trip** between the gateway and that
worker, including queueing. It is not a bandwidth test, Wi-Fi signal reading
or Internet packet-loss estimate. The report counts replies, shows the latest
probe's age, median and p95 of successful round trips, and the latest six in
time order. It retains up to 64 probes from the last 15 minutes in memory on
that connection only. Reconnecting starts a new history, even with the same name.

Workers offering `env.status.v1` answer a small echo about every 30 seconds
and on status checks when needed. Attached guests are checked only on demand.
Echoes and resource requests have separate three-second deadlines and cannot
authorize or cancel workspace calls. Older workers still appear, with timings
from existing native liveness probes when available. Update and reconnect the
worker for full readings. After updating the CLI, launch a new serverless
window to use the new worker. Existing windows keep their original relay.
The gateway alone cannot upgrade a pinned laptop.

### Opt-in GitHub on mobile

Choose **Connect GitHub** on the phone and approve Jcode Mobile on GitHub.
This is a GitHub OAuth App, not an installation: the fixed `repo workflow`
request covers private and public repositories and changes to Actions workflows
without a repository picker. GitHub still enforces the user's access, branch
rules and organization restrictions. Existing fine-grained links remain scoped
as before until explicitly disconnected. Never put credentials in prompts,
remotes or commands. The optional `sandbox.github.v1` turn
envelope is unpacked after authentication and before turn preparation. The
reusable token stays with the HTTP turn, outside the provider, session, worker
protocol and durable checkpoint. GitHub enforces repository access. The login
and numeric ID are for commit attribution only.

On a live computer-backed serverless chat, send a **new message** from the
linked phone. This requires an updated phone, an updated Jcode process on the
computer and a gateway advertising both `sandbox.github.v1` and
`sandbox.github.relay.v1`. The phone sends an authenticated GitHub envelope
directly to `POST /v1/mobile/github/relay` after the account service accepts
the local message. The computer forwards only the service's command UUID on
the initial authorized turn request. Neither the message nor the command
queue carries GitHub credentials.

The gateway matches the verified account, session and command in memory in
either arrival order. An unmatched delivery expires after 120 seconds. The
first sandbox Bash command fixes Git access for the turn. A missing link does
not retry, delay the turn for a match or fall back to another message. Busy
queues, slash commands and resume requests do not opt in. If the link was
missed, send a fresh phone message after the current turn finishes. Check the
remote ref before repeating a push with an unknown outcome.

Only Bash on the private sandbox socket receives temporary Git config.
It rewrites GitHub HTTPS and SSH remotes for that process and sends a disposable
bearer header to the gateway's smart HTTP route. Code in the same account's
guest can use the grant while active. Receipt, cancellation, lost worker or end
of turn retires it. No reusable credential is installed on a shared device or
kept on a warm guest. The route accepts only upload-pack and receive-pack,
rejects redirects, and caps each request at 32 MiB and each streamed response
at 1 GiB. This is not a general GitHub API proxy. Mobile disconnect applies to
future messages.

A ticket alone is insufficient. At issuance the authenticated tenant and scoped
session must match the original sandbox connection. Before accepting a pack and
again before adding GitHub authorization, the relay checks the same registered
command, live turn, original grant deadline and dedicated guest address. Ending
a command prevents new authorization, not completion of an operation already
sent. Connecting an owner laptop never forwards the phone's Git configuration.
Tools on the laptop run as its local user and can use that user's credentials.

**Deployment contract:** use a dedicated public IPv4 per account's active guest.
The public address verified at SSH admission must also be its egress address
for the entire lease. The TLS proxy on the gateway host must **replace** client
`X-Forwarded-For` with a single observed IPv4 and connect via `127.0.0.1` or
`::1`. Keep this listener private to a trusted host. Do not run behind shared
NAT, a shared outbound proxy or an ingress that trusts user forwarding headers.
Missing, ambiguous and unequal source addresses fail closed. Do not silently
fall back to ticket-only access. The [verification ledger](../verification/hosted/README.md#owner-laptops-and-github)
records the proof boundaries and repeatable release checks.

The ticket table is local to one gateway generation. Avoid a cutover during
active Git transfers. If the route changes mid-command, check the remote ref
before retrying. Never replay a push on a lost receipt.

#### Operator setup: GitHub OAuth

Register the Jcode Mobile OAuth application with expiring tokens enabled, no
device flow or wildcard matching and one exact redirect URI:
`https://runtime.jcode.sh/v1/mobile/github/callback`. On each Linux gateway,
provision `/etc/jcode-mobile-github/oauth.json` from the secret store before
starting the generation. Use a root-owned directory (0750) and regular file
(0640), both grouped for the gateway. The only JSON fields are `client_id`
and `client_secret`. Never include the secret in a mobile build or a release
archive. Rotate with overlapping GitHub client secrets, roll the gateway,
verify exchange and let the previous generation drain before retiring its key.
An absent or invalid file disables the broker, not normal chats or legacy Git.

- `GET /v1/mobile/github/config` publishes only the client ID. The phone
  generates state and S256 PKCE materials locally and requests `offline_access`
  in addition to the fixed repository permissions.
- The HTTPS callback checks GitHub's optional `iss` against
  `https://github.com/login/oauth` after one percent decode. It redirects only
  a bounded state and code or denial to `jcode://github/callback`. Duplicate or
  mismatched issuers fail with a static retry page, never a deep link. Do not
  enable URL query logging or response caching on this route. The phone matches
  its pending state, account and visit.
- `POST /v1/mobile/github/token` requires the production account bearer.
  The only requests are the client ID with a code and verifier or the client
  ID with a refresh token. The broker sends these to GitHub over HTTPS with
  redirects and retries disabled. The phone keeps the rotating refresh grant
  in protected storage. The turn envelope carries only current access, never
  the refresh token or OAuth app secret. No grant is stored by the gateway.

### Native serverless chats

On a streaming gateway advertising `env.sandbox.v1`, an eligible signed-in
native client checks enrollment with a read-only request. The initial hosted
OpenAI or Anthropic turn opts in with the capability, a turn UUID, a tenant
grant and a matching account bearer. The gateway verifies the account before
running the turn. The bearer is not part of history, tool arguments, worker
frames, checkpoints or handoff resumes. Only the workspace choice persists.
Older clients, custom gateways and worker-provided inference do not opt in.
The submitting device still handles its own callbacks when the sandbox is
selected for workspace tools. A transient failure of the reverse device
connection does not block an enrolled text chat if the gateway and account
are reachable. Voice, video and worker inference still require their device.

#### Searching previous chats

On an allowed native turn, `session_search` searches completed prompts and
replies in the authenticated account's hosted transcripts. It excludes the
current session unless `include_current` is set. It uses transcript update
times for date filters. Even `exhaustive` is subject to service scan limits.
Use `conversation_search` for history restored into the active turn instead.

The gateway binds the account store and session before the agent runs and
checks the exact execution identity again on each search, including nested
calls. No local session files, todo titles, external imports, search caches,
checkpoint prompts or raw provider context participate. A missing binding or
unreadable store never falls back to local search. Cloud phone turns and
swarm workers do not get this tool. The boundary is the account, not the
working directory or selected device.

#### Waiting for a long Bash command

Wait on the **gateway** task ID with `bg`. A foreground timeout does not
mean the shell stopped. Older native workers such as v1.11.7 can move the
command to a device-local task after ten minutes. If the original turn
permits `read`, the gateway can observe that task's status and output over
the same selected connection. It does not run a helper shell, follow a
replacement worker or submit the command again.

The gateway checks the session and task owner, then checks the terminal
record again after reading output. The legacy wrapper's zero is **not**
the command's exit code. Check the output when the exit is unreported.
Missing, inconsistent or clipped evidence stays unknown. A hosted `bg cancel`
can stop waiting without stopping the command. If the outcome is unknown,
check the original device and logs. Do not rerun the command automatically.

#### Moving a running Bash command to the background on mobile

When `/health` advertises `turns.background.v1`, send a single authenticated
`POST /v1/sessions/<session>/turns/<turn>/background` with JSON
`{"tool_call_id":"<running Bash ID>"}` and the executing provider's tenant
grant. For a native chat, include `X-Jcode-Continuity-View: mobile` as for
phone interleave. Omit it for a direct `session_exec-` chat. Do not send a
command, account bearer, replacement turn ID or new turn.

Only HTTP 200 with `{"moved":true,"tool_call_id":"<same ID>"}` confirms
that the gateway adopted the running command's original receipt. It does not
confirm an exit. The worker and its deadline are unchanged. A stale call,
nested Bash, unavailable owner or restricted `bg` returns 409. If delivery
is uncertain, observe the original turn rather than retrying the POST.

#### Watching an active native reply on mobile

The authenticated mobile `/continuity` history includes the active reply in
stream order. Consecutive text deltas share a row. Each tool keeps one row at
its first appearance, even if several calls finish out of order. The roles
`tool_start`, `tool_running`, `tool` and `tool_failed` mean preparing, executing,
succeeded and failed. By default these rows contain only the tool name and call ID.
On a mobile continuity GET, `X-Jcode-Phone-Tool-Intents: 1` also requests the
display purpose of each call. Only a complete, keyed JSON object can supply a
top-level string `intent`. For provider-native `web_search` calls without a
stated purpose, the gateway uses the provider's normalized `query` as the label
once it arrives. Page labels omit URL credentials, parameters and fragments.
The gateway sends a fresh `tool.input` object with just that single-line,
redacted `intent` (up to 200 characters plus an ellipsis). It never forwards
the raw arguments, output or private reasoning in live rows.
An intent-bearing success uses `tool_succeeded`, not the result-bearing `tool`
role. Missing or invalid descriptions keep the original name-only shape.
Status and visible intent changes invalidate the history cursor even without
new assistant text. Replace the displayed snapshot on a changed read, including
on commit. These rows are never execution receipts.

A separate mobile continuity opt-in, `X-Jcode-Phone-Tool-Metrics: 1`, asks for
numeric display data. A completed live call uses `tool_succeeded` or `tool_failed`
and carries `output_bytes` in the same display object, even without an intent.
This is the original UTF-8 size of that result before live relay truncation,
not input size, provider usage or billing. Only a successful, verified file
receipt can also carry `changes: [added, removed]`. A missing size (including
an older owner with a cropped result) is unknown, not zero. Committed failed
calls use `tool_error` instead of `tool` for these clients. Stored results and
legacy clients otherwise keep their normal representation. Completed native
searches appear in saved history with their display label and search summary,
not the provider's raw replay item.

After a rolling switch the new gateway can make one private, passive progress
read from the pinned lease holder. It applies the same display filter locally.
The separate phone progress endpoint still returns only injection receipts.

#### Send before history or a previous reply is ready (`native.inbox.v1`)

An eligible Mobile client can hand a new message to the original hosted
chat without first loading its history. Advertise `native.inbox.v1` alongside
`native.continuity.v1`. Require both the hosted tenant grant and matching
account bearer, `X-Jcode-Capabilities: native.inbox.v1` and a fresh canonical
UUID in `X-Jcode-Turn-Id`. `POST /v1/mobile/native-inbox` accepts just
`session_id`, `content` and optional `images` using the native media limits.
The client cannot choose history, provider, revision or active turn. This is
not an injection into a running turn and never creates a new session.

`202` acknowledges durable receipt, **not** execution. The response identifies
`tenant_id`, `session_id`, `turn_id` and `state`. The gateway saves the payload
and ordered manifest under the tenant's `native-inbox/` before responding.
It owns the wait even if the phone disconnects. Each chat holds at most eight
outstanding messages and 64 MiB of queued payloads. A duplicate ID and the
same message bytes return the existing receipt. Changed bytes conflict.
Keep only the latest 64 completed inbox receipts. Never reuse an old ID.

After a lost acknowledgement use the tenant grant and
`X-Jcode-Continuity-View: mobile` on the read-only, uncached
`GET /v1/sessions/<session>/inbox/<turn>`. Only the exact identity counts.
`queued` and `running` are pending. `committed` means the saved turn won.
`blocked` or `failed` requires review. A missing receipt, timeout or malformed
response is **not** permission to resend. Only an unsupported capability or
a definite missing checkpoint on the original POST permits legacy routing.

The gateway checks account eligibility, the saved provider and pending
computer delivery, checking again after a wait. It revalidates the exact
committed predecessor under the existing turn lease. A stopped, uncertain or
superseded predecessor cannot release a dependent turn onto a different base.
Queueing never extends the submitting grant. Live tasks hold their own payload
lock and count toward drain. A new generation may adopt only unlocked entries.
An already attempted turn is reconciled, never submitted again. Without the
original in-memory authorization, only an unattempted entry with an unexpired
grant and clearance less than five seconds old can start. No account bearer,
GitHub permission or device authority is restored from the queue.

Roll the gateway first and verify its revision and both capabilities before
enabling the phone path. No relay migration or auth proxy upgrade is required.
To test locally, build both library test binaries with `justrust test --lib
--no-run` for `-p jcode-mobile-core` and `-p jcode-serverless` in their own
checkouts. Run the latter with `JCODE_TEST_SESSION=1`, isolated `JCODE_HOME`
and `TMPDIR`, `JCODE_INBOX_CLIENT` pointing to the first executable and
`--ignored --exact gateway::continuity::tests::native_inbox::paired_mobile_process`.
The phone process exits before the busy turn releases. The test checks both
commits by UUID and their order without any further client request.

#### Follow up during an active native reply

An active continuity snapshot is not a writable inbox. A phone must check
the same tenant, session, provider, prior revision and active turn again,
then read `GET /v1/sessions/<session>/turns/<turn>/progress` before sending
text to that turn's `POST .../interleave`. Mark both with
`X-Jcode-Continuity-View: mobile`. The grant authenticates the tenant, not
the view header. Reading needs only a hosted account grant. Writing needs
the original provider and one user message with a fresh client UUID. Don't
send an account bearer, a replacement turn ID or client history.

The mobile progress response is uncached and includes only a sequence and
user injection IDs. Only an `interleaved` event for `display_role: user`
with that client ID proves delivery. A 202 means queued. If the reply ends
or the connection disappears first, keep the draft for explicit review.
Never use `/result`, retry a POST, or open another turn to resolve it.

#### Reducing a hosted request

Tool definitions count toward a provider's input allowance even on the first
message. With a native client and gateway supporting `tool_scope.v1`, use
`jcode --serverless --tool-profile none run 'Explain recursion'` for text only,
`--tools read,agentgrep` for a named subset, or `--tool-profile minimal` for
basic workspace tools. Minimal includes shell and file changes. It is **not**
a sandbox. `--disabled-tools` removes names after selection.

The client sends a per-turn restriction, not tool definitions or permission
to use anything the gateway would otherwise block. This also applies to nested
calls and new hosted workers. A restricted submission fails before inference
if the gateway lacks the capability or the provider controls its own tool loop.
Older clients, including v1.11.7, do not forward these restrictions. Updating
only the gateway cannot make those clients request a smaller tool set.

Restricted turns use `scoped-turn` and `scoped-resume` instead of `turn` and
`resume` so a rollback between the capability check and submission cannot
silently drop the policy. They can hand off with the original policy, but a
gateway restart does not automatically dispatch a queued restricted turn.

An OpenRouter **prompt** rejection requires less input. Lowering the output
limit alone cannot fix it. For a rejected **output reservation**, an updated
worker can correct an implicit limit once before inference. It keeps explicit
limits, the selected account and model. If other requests are holding credits,
wait for them to finish. Safety refusals are not routing failures. If a worker
disconnects without a receipt, check the conversation and workspace before
resubmitting anything. A missing reply does not mean the operation failed.

### Direct mobile Cloud chats

For enrolled accounts, a gateway advertising `mobile.cloud.v1` serves the
phone directly. `POST /v1/mobile/cloud` handles session operations under a
tenant grant. `POST /v1/mobile/turn` also requires a matching account bearer
and a new turn UUID. The gateway restores committed history under the session
lease and streams the native turn. The bearer is not saved in the transcript,
forwarded to an execution guest, or reused for another turn.

On a blank chat, the discovery grant is not a model pin. The gateway reads
the account's routing snapshot and chooses the highest-ranked eligible pool
with an automatic Anthropic or OpenAI primary. Missing or unsupported policy
keeps the discovery default. The phone obtains a matching grant for the same
tenant **before** submitting the first prompt. This selection neither opens a
workspace nor changes an existing chat, fork or explicit model choice. A failed
turn is never replayed to select another provider.

If the proxy cannot renew an OAuth login **before inference**, an automatic
chat with no account or sign-in method pinned can use the next eligible
login for that same provider. Both logins must already be enabled for
automatic switching. This includes API keys only when explicitly enrolled.
The model, tenant grant and turn stay the same. A changed vault revision,
an ambiguous proxy failure or a failed login with no eligible alternative
does not authorize switching accounts. No environment selection is needed.

An awake computer, a native session, a synced chat or a regular reverse
worker does **not** give Cloud access to the computer. On a gateway with
`mobile.device.v1`, an owner can explicitly share a computer:

1. Ask the Cloud chat to list environments. If none are shared, the tool
   includes a command with this chat's exact `session_exec-...` ID.
2. Sign in to the same account on the laptop (`jcode account login`). From
   the desired starting directory run, substituting the full ID:

   ```sh
   jcode server share --session session_exec-REPLACE_ME --name xps14
   ```

   **This grants full local shell and file access as your user.** Neither
   the current directory nor `--workdir` is a sandbox. Only share with a
   trusted chat. Omitting `--name` uses the hostname. Use `--all-chats`
   *instead* of `--session` only to authorize every current and future
   direct Cloud chat on the account while this command runs.
3. Leave the command running and ask the chat to use xps14. The agent must
   call `env action=switch name=xps14` separately for each turn that needs
   it. A failed switch or sandbox connection attempt clears the previous
   route, even if the arguments were invalid. Listing, waiting and status
   checks do not change the selection. To revoke, press Ctrl-C
   on the laptop. Stopping access cannot undo already executed commands.

The foreground client connects outbound over HTTPS. The dedicated
`POST /v1/mobile/device` upgrade requires a signed worker grant and a matching
account bearer. A grant lasts at most one hour, not the lifetime of the socket.
When both sides acknowledge `x-jcode-device-lease: v1`, they independently
reverify the original login two minutes before expiry. A successful check
extends the live permission, not the connection or any command's timeout.
It does not require another enrollment or switch. Temporary verification
failures retry only inside the existing permission. A denial or actual expiry
ends access. If either side lacks this feature the old fixed expiry applies.
The client obtains a fresh grant when reconnecting and stops if the saved
login is removed or changes. Device names are unique per account (up to
8 simultaneous shares). A replacement connection needs a new explicit switch.
Both ends enforce the account and allowed chat. The laptop only accepts
`bash`, `read`, `write`, `edit`, `apply_patch` and `agentgrep` in the agreed
starting directory. It cannot act as a callback or inference worker. Swarm
children cannot inherit the shared laptop. A warm guest can be reused with
`action=sandbox` but must also be selected on a new direct phone turn.
A missing selection or lost device
never routes tools to a warm sandbox, native worker or gateway command pool.

### Persistent owner laptop access (Linux)

On a gateway advertising `env.owner_device.v1`, an installed Linux client
can make one computer available to **all current and future verified hosted
chats on the same Jcode account**. This includes direct Cloud chats, phone
continuations and native hosted turns with fresh account authorization. It
is separate from a native reverse worker and the foreground shares above.
Nothing is enabled by signing in, updating, or using `--all-chats`.

**Enrolling grants full shell and file access as your local user.** Use it
only on a trusted account. The starting directory is not a security boundary.
With your normal saved production login and a systemd user manager, run the
installed version once (not a development checkout or a session with
`JCODE_HOME` set):

```sh
jcode server laptop enable --name laptop
jcode server laptop status
```

The default name is `laptop` and the default starting directory is your home.
Use `--workdir /absolute/path` to choose another. The service starts with
your Linux user session, connects outbound and reconnects after network
loss or sleep. The CLI's `jcode server laptop status` checks local enrollment
and systemd. To check the link and resources, ask the agent for `env action=status`.

| Turn | Discover and select using the env tool |
| --- | --- |
| Direct Cloud chat or phone continuation | `action=list` then `action=switch name=laptop` |
| Native hosted chat with account verification | `action=list` then `action=switch name=owner:laptop` |

The agent can select an **owner-enrolled** computer without asking for
permission again. Use the exact listed name. The native prefix distinguishes
a regular session worker with the same name. Listing and waiting never
switch. Selection applies only to the current turn and connection. A
reconnect requires a new switch, not another enrollment. There is no
fallback to another computer, sandbox or gateway shell. A child agent does
not inherit the laptop. A tenant grant alone, provider login, device name,
chat ID, old receipt or matching directory cannot authorize a call.

The gateway checks the independently verified account against the signed
grant on both connections. Only the current authorized workspace can select
or use its account's device. During an admitted turn with `env` access,
the gateway rechecks the original account 45 seconds before the turn's
computer permission expires, or immediately if a cached grant is already
in that window. A matching response **before** expiry renews that permission
for one hour from confirmation without a phone prompt. Timeouts and transient
failures retry with bounded backoff inside the old lease. A denial or changed
identity closes access. The check starts only after the first usage reservation.
It continues during a passive todo wait without polling the executor or
waiving the next reservation. There is no grace period, replay or renewal after
the executor stops, and no credentials are saved for restart. This does not
renew GitHub, handoff, inference or the laptop connection. If the laptop
reconnects on the same gateway, the agent can list, wait and explicitly
switch again in the same turn. A connection on a different gateway is not
automatically visible to the old turn.

The laptop checks the pinned account, login,
local enrollment, grant lifetime, private worker namespace and directory on
every call. Neither the service file nor the enrollment stores a bearer token.
See `verification/hosted/README.md` for the exact bounded policy checks.

During a rolling upgrade, the **old** gateway and the laptop must both
negotiate `x-jcode-owner-drain: v1` on the authenticated owner connection.
A drain notice carries only a boolean. The laptop requests a fresh grant and
registers through the usual public endpoint while the old link finishes its
work. The two links share no receipts or selection. New turns must still
select the device. No command is replayed or moved. A restored link can
serve again on rollback. Up to eight registrations can overlap. At the
limit the laptop waits for a free slot instead of evicting a busy link.

Older peers and explicit shares keep their single-link behavior. In particular,
**the first upgrade from a legacy gateway cannot signal a busy laptop**.
Check device availability from a new turn, not only the laptop service status.
Do not restart a busy worker or resubmit its command to force a reconnect.

If Wi-Fi drops, an upgraded owner laptop can return a completed Bash result
to the original turn. When both upgrades also negotiate `x-jcode-owner-jobs: v1`,
the enrollment can keep up to 16 **running** commands per connection. An I/O
loss gives the same gateway up to 10 seconds to reconnect and claim the job,
not 10 seconds to finish it. A claim waits for the original process within
its original deadline and the issuing grant. It asks only for the original
request ID in the original chat. It never sends the command again or selects
the reconnected laptop for later work.

Stop cancels the job, including a resumed wait. While offline no control can
be delivered. A cancelled waiter can send a cancellation to the verified
successor, and the worker independently stops unclaimed jobs at the earlier
of the reconnect cutoff and grant expiry. A second link loss ends a resumed
wait. Logout, suspension, a changed enrollment, malformed requests and
revocation clear retained work. Ordinary shares, older clients, other tools
and excess calls retain socket-scoped cancellation. This is not a durable
queue and does not survive a worker restart.

The device keeps up to 16 small Bash replies per connection in memory
(64 KiB each, available for 60 seconds). Only the immediately preceding
connection is eligible. The `x-jcode-owner-receipts` upgrade header offers
`v1` or `v1:<previous socket UUID>`. A fresh UUID in the authenticated 101
enables this path. The gateway checks both device grants, the turn, owner,
directory, name and socket identities. Logout, sleep, a changed enrollment,
or an absent or incomplete result cannot authorize recovery. If the outcome
remains unknown, the live agent gets a tool error and can check the original
workspace. If the whole turn stopped, [review the original chat](DESKTOP_RECONNECT.md#acknowledging-a-tool-with-an-unknown-outcome).

To revoke, run `jcode server laptop disable` on the laptop. With an older
launcher use `~/.jcode/builds/laptop/jcode server laptop disable`. This removes
local consent before stopping the service. It does not undo completed work.
Signing out or changing the saved key stops access. To change the account,
starting directory, name or pinned binary, disable and explicitly re-enable
using the desired installed build.

### Environment activity on mobile

The row beneath the composer shows **visited** workspaces, not inventory.
A successful selection or a dispatched workspace tool counts. Listing,
waiting, connecting a share, model output and failed switches do not. Each
chat keeps up to 32 entries in visit order. Sandbox numbers follow verified
guest identities, not SSH connections. The same guest keeps its number
on reconnect. The current broker leases one live guest per account.

Each entry shows a guest or computer icon and a busy, idle or offline cue.
Overlapping calls stay busy until the last finishes. An idle or historical
entry does not imply selection or permission. Display snapshots contain
only `kind`, `name` and `state`. They travel on progress updates, attachment,
history and terminal replies. A terminal `/result` lookup must send
`X-Jcode-Execution-Environments: 1` to request the stored receipt. Clearing
Cloud history clears its visit list. No snapshot restores workspace access.

A terminal receipt records the state at completion, not a live query. A
sandbox child can still be working when its coordinator finishes. The phone
settles its busy indicators on turn exit. Reopening the chat or starting a
new turn reads current activity, including work that began between turns.
Reconnecting a visited computer can bring its indicator back to idle without
adding another entry or authorizing tools on the replacement connection.

### Sandbox lifetime and acceptance test

Only `env action=sandbox` with the connect operation can contact the execution
broker. The runtime pins the guest's SSH host key and probes
`jcode-sandbox-worker-v1` before exposing it. Chats have separate channels
but can share the account's guest and filesystem. The gateway drops an idle
channel 60 seconds after the last outstanding call completes. The guest's
own idle grace is 180 seconds after disconnect, with a four-hour hard lifetime.

The gateway, execution image and mobile client are separate releases. Verify
the worker-capable guest and guarded gateway before distributing the phone
build. Keep the existing SSH relay for older clients and persistent VMs.
To run the isolated acceptance test, use a reviewed local execution image,
the matching backend fixture and the app-core test executable returned by the
hosted build:

```sh
JUSTRUST_REMOTE=force justrust test --locked -p jcode-app-core --lib --no-run
python3 -B scripts/serverless/test_sandbox.py \
  --guest ../solosystems-backend/infra/jcode-cloud/execution \
  --image "$LOCAL_GUEST_IMAGE" --binary "$APP_CORE_TEST_BINARY" --production-idle
```

This exercises both direct Cloud and laptop-connected routing using a scripted
provider, synthetic tenants and an internal Docker bridge. It requires no
production account, sandbox admission or model request.

## Goal

Replace "one persistent VM per user" (`docs/JCODE_CLOUD_AWS.md`) with three
parts that scale independently:

```mermaid
flowchart LR
  C[Local client: TUI, desktop, mobile] -->|session protocol| R[Agent runtime]
  R -->|model API| M[Model providers]
  R -->|exec protocol| E[Execution environment]
  E -->|source sync + build request| J[Hosted justrust fleet]
  E --> W[(Workspace snapshot)]
```

| Part | Holds | Does not hold |
| --- | --- | --- |
| Client | UI, device credential | conversation state, workspace |
| Agent runtime | model loop, session, hooks, policy, telemetry, todo, swarm, memory, MCP, web tools | the workspace, a shell |
| Execution environment | the checkout, a shell, background tasks | model credentials, the conversation |
| Hosted justrust | Rust toolchain, target directories, dependency cache | anything else |

The persistent VM does all four jobs at once and is sized for the heaviest
(Rust compiles: the tier table goes up to 8 vCPU and 32 GiB). Once compiles go
to the build fleet, the execution environment only edits, greps and runs light
commands, so it can be small, start on demand and stop when idle.

## What exists today

- `jcode serve` is one process that runs the model loop and executes every
  tool in its own OS environment. Cloud moves that whole process to a VM.
- `jcode cloud ephemeral` creates short-lived machines with a TTL, but each is
  still a full Jcode server reached over SSH.
- Tools dispatch through `Registry::execute` in
  `crates/jcode-app-core/src/tool/mod.rs`, which wraps the call with hooks,
  policy, telemetry and the context guard. That single call site is the seam.

## The execution seam (prototype, measured)

`crates/jcode-app-core/src/tool/remote_exec.rs`.

- The runtime reads `JCODE_EXEC_WORKER`, a shell command whose stdin and
  stdout carry newline-delimited JSON. `JCODE_EXEC_WORKDIR` names the
  workspace path inside the environment. Managed sandboxes and upgraded
  worker connections can instead negotiate [Form wire v1](FORM_WIRE.md).
- `jcode server exec-worker` is the other end. It builds a tool registry with
  a provider that refuses every model call, and serves `call` and `cancel`
  frames, answering with `result` frames. Calls run concurrently.
- Routed tools: `bash`, `read`, `write`, `edit`, `apply_patch`, `agentgrep`.
  Everything else stays in the runtime, including `bg`: a slow remote call is
  an ordinary pending future in the runtime, so its background manager adopts
  it and completion notices and wakeups need no protocol support. `bash` with
  `run_in_background` is adopted the same way. `batch` and `codemode` subcalls
  are routed one by one because they go back through the registry.
- Dropping the runtime's future (user interrupt) sends `cancel`, which aborts
  the task in the worker. A dead worker fails its pending calls and the next
  call starts a new one.

Because the transport is just a command, the same runtime reaches a local
process, `docker exec -i`, `ssh host`, or a relay to a serverless sandbox
without code changes.

### Measured on 2026-11-13

1. Unit test `worker_runs_workspace_tools_and_refuses_runtime_tools`: the
   worker writes a file and runs a shell command in its directory, and refuses
   `todo`.
2. End to end: `jcode run` on the host with
   `JCODE_EXEC_WORKER='docker exec -i <box> jcode server exec-worker'` and an
   `ubuntu:24.04` container holding only the source and the jcode binary. The
   model's `bash` call returned the container's hostname, and its `write` call
   created `marker.txt` in the container's workspace and not in the host
   checkout. Model credentials never entered the container.
3. Full chain: in the same kind of container, with no cargo or rustc, the
   model edited `src/lib.rs` and ran `justrust remote test`. The call passed
   the 3 second foreground budget, was moved to the background by the runtime,
   and `bg wait` returned the result: 2 tests passed on the hosted fleet.

The first full-chain attempt failed and shaped the design: with `bg` routed
to the worker, the runtime adopted the slow call under a task id the worker
had never heard of, so `bg` answered "Task not found".

### Prototype limits

- One worker per runtime process. Production needs one per session (or per
  workspace) with its own lifecycle.
- No interactive stdin forwarding (`stdin_request_tx` is not carried).
- Tool output arrives whole, not streamed. Long `bash` calls show nothing
  until they finish.
- Tools that read files in the runtime process see the runtime's disk, not
  the workspace: image attachments, `open`, `side_panel` file reads, LSP,
  selfdev. Each needs routing or an explicit "not available" answer.
- The system prompt still describes the runtime's machine (OS, cwd, git
  status). It must describe the execution environment.
- A command still running after ten minutes is promoted inside the worker,
  where the runtime's `bg` cannot follow it.
- Background output is not visible until the command ends, for the same
  reason as the streaming limit above.
- The worker binary is the full 346 MB selfdev `jcode`. A real image wants a
  small worker-only binary.

## Rust compiles from a source-only sandbox

The claim that makes a small sandbox viable is that it never compiles. Tested
in the same toolchain-free container with the static `justrust` client and the
account's `jcode-subscription.env` mounted read-only:

- Sign-in works: `justrust remote use hosted` reported the account and plan.
- `justrust remote test` failed: `cargo metadata: No such file or directory`.
  The client shells out to local cargo to learn which directories to mirror.
- Fixed in justrust commit `d3cdab706` (`src/remote_build.rs`): when cargo is
  absent, fall back to the manifest walk the build daemon already uses. Its
  unit test passes. Not in a published release yet: the runs here used a
  candidate binary built from that commit.
- With the fix, a workspace at `/work` still failed: `cannot create /work on
  the remote machine`. The fleet mirrors source at the same absolute path and
  its `jcode-mkdir` wrapper only allows paths under `/home` or `/Users`.
  **The sandbox image must keep the checkout under `/home`.**
- With the checkout under `/home`, `justrust remote test` passed from the
  container in 8.1 s, of which 6.3 s was connecting to an idle build machine.
- The client also needs `ssh`, `rsync`, `curl`, `git` and `tar` in the image.
- Every sandbox path becomes a mirror on the build machine. Sandboxes that
  all use one fixed path would collide per account, so the path needs a
  session or repository component.
- Known gap in the fallback: a path dependency outside the repository that
  only a workspace member names is not mirrored.

Other languages have no build fleet. Node, Python and Go work run in the
sandbox itself, so sandbox size is still a per-project setting.

## Where the execution environment runs

Decision (2026-12-04): everything runs on our own AWS infrastructure, not a
third-party sandbox platform. Execution environments are microVMs on the same
kind of pool hosts the hosted justrust fleet already runs
(`~/justrust-cloud/docs/shared-build-pool.md`): large EC2 hosts running Cloud
Hypervisor, one microVM per active environment.

| Property | Plan on the AWS pool | Reused from the build pool |
| --- | --- | --- |
| Isolation | one Cloud Hypervisor microVM per environment, account-scoped | slot launcher, isolation tests |
| Start | on demand when a session needs tools, stopped when idle | warm pool hosts, no per-user EC2 boot |
| Size | small by default (edit, grep, light commands), per-project override | balloon with free page reporting |
| Disk | per-account encrypted image, kept across sleeps | elastic pool storage, workspace snapshots |
| Builds | Rust goes to the build fleet over the private network | same hosts or same VPC |
| Exec | worker stdio carried by the pool agent to the runtime | pool agent and router |

Because the disk image persists per account, workspace persistence becomes
"reattach the image", not "restore a snapshot or re-clone". Snapshots to EBS
or S3 are backups and the path for moving an account between hosts.

Long-term target: the sandbox is [Frame Kernel](https://github.com/1jehuang/framekernel),
a Rust kernel running directly on AWS
`.metal` hosts with tenants isolated by the kernel instead of per-tenant VMs.
It gives ~0-5 MB idle RAM per tenant, one shared page cache, and CoW
snapshots for freeze/thaw. It is not production ready (P0 isolation not
verified end to end, Jcode not yet run in the guest). The microVM pool above is
the interim host. Keep the worker protocol unchanged so the swap only replaces
what starts the worker.

Alternative kept for comparison: the existing ephemeral machines API (full
EC2 VMs, already built, slow to start). The seam does not care.

The agent runtime is a long-lived Rust process holding a streaming model
connection, a session and MCP children. It does not fit a Worker isolate. It
needs a container or small VM per active session (or a shared pool), with
session state written to durable storage so it can stop between turns.

## Open problems, in order

1. **Workspace persistence.** Per-account disk images on the pool keep
   uncommitted and untracked files across sleeps. Open: image placement when
   a pool host is full or lost, and backup cadence. Measure wake time with a
   reattached image.
2. **Runtime placement and state.** Sessions are files under `~/.jcode` and
   in-memory state in one server. A stoppable runtime needs them in a store.
3. **Credentials.** The sandbox needs git and build credentials but no model
   keys. `docs/cloud-environment.md` already defines a typed, allowlisted
   fetch protocol that fits.
4. **Latency.** Every tool call gains a network round trip. Unmeasured.
   `docker exec` locally says nothing about a real relay.
5. **Cost.** End-to-end cost is unknown. The dashboard can estimate one
   component of a shared EC2 runtime's running-hour price, not the cost of a
   user's sandbox, builds, or model calls.

### Memory headroom for a gateway roll

Draining processes still own live turns and can keep using memory after the
switch. The Linux rollout helper checks headroom before starting the next
process and again before switching traffic. It requires at least 768 MiB of
available RAM, 1,536 MiB of available RAM plus free swap, and no more than
0.5% full memory stalls over either 10 or 60 seconds. Missing counters block
the roll. A failed second check removes only the unexposed candidate. Wait
for the older processes to drain or add capacity. Never stop a live owner to
make room for a rollout.

On Linux, `jcode server serverless-gateway` checks for freed heap pages once
a minute, including while draining. The default threshold is 64 MiB of
retention growth above the post-trim baseline. Set `JCODE_HEAP_RETENTION_TRIM_MB=0`
to disable these checks. They neither close workers nor release live data.
Only newly started binaries pick up this change. The rollout checks above
still apply. To exercise a draining glibc build with synthetic sessions, run
`python3 scripts/serverless/test_gateway_heap.py --binary /path/to/jcode`.
Repeat with `--disabled` for a control.

### Last error in the Sessions dashboard

**Last error** shows when the gateway last sent a turn error for that session,
its HTTP status code, and a preview of the client-facing reason. Select the row
for a wider preview, including on narrow terminals. A later successful turn does
not clear it. A dash means no recorded error is available, not that the session
has never failed. Older gateways do not report these errors. The gateway keeps
only the latest error per tracked session and includes it only in authenticated
admin status.

### Onboarding dashboard and read-only replay (`client_view.v1`)

Run `jcode-onboarding-tui` and press Enter on a person. Replay prefers their
latest foreground session and can open before the first prompt. See the
[dashboard guide](../crates/jcode-serverless-tui/README.md#onboarding-dashboard)
to select a specific timeline event instead.

The hosted TUI sends display reports only when telemetry and **Feature usage**
are enabled. It rechecks consent before each send. Reports are separate from
chat: an older gateway can reject them without interrupting turns. The gateway
keeps the last reported frame and up to 128 actions per session for the 48 most
recently updated sessions per tenant. Actions include registered command names,
setup choices and markers for model selection or shell use. Reports exclude
keystrokes, arguments, shell text and screen contents. Saved chat can still
contain prompts.

**Client** and **Header** describe the last reported frame, not the screen at
each turn or a live connection. **Ever seen** means the client displayed the
header at least once, not that the person read it. Missing or incompatible
reports mean **unknown**, not hidden. In **Background · reconstructed**, any
recovered chat comes from a memory worker's input, not a second conversation
with the user.

### Interpreting the shared-runtime hardware estimate

Authenticated admin status may include `tenant_hardware`. On Linux the gateway
times each tenant executor future's polls with the thread CPU clock. For the
last complete 10-second window, a tenant's share is its observed CPU seconds
divided by `(10 seconds × host logical CPU count)`. A poll crossing the window
boundary is omitted. Time asleep, other processes, separately scheduled tasks,
and remote workers are not charged to that turn. With no usable window, report
unknown. In a valid idle window, the observed component is zero.

The dashboard multiplies that share by the existing Cost tab's bundled EC2
running-hour rate only when its observed running instance ID matches the
gateway's locally cached cloud-init instance ID. This is a CPU-based allocation
of the host price, not a separate AWS CPU price, an additional charge on top of
the host, or a tenant bill. There is no per-tenant RSS measurement or RAM charge.
Missing rates and unmatched hosts remain unknown. This calculation adds no AWS
requests to a status poll.

`tenant_session_disk_bytes` counts logical bytes of regular session files, not
allocated EBS capacity. The gateway samples directory metadata in the background
at most once per five minutes, with a tenant and entry limit. Missing entries
are unknown. Disk bytes are not converted to RAM or included in the USD/hour.

## Next steps

1. Release justrust with the no-cargo fallback so a sandbox image can
   install it normally.
2. Stream tool output over the protocol, and forward commands that outlive
   the worker's foreground limit.
3. Per-session workers and an environment-aware system prompt.
4. Run the worker in one microVM on an AWS pool host behind the runtime, and measure
   cold start, per-call latency and workspace restore time.
5. Decide workspace persistence from those measurements.

### Optional idle worker auto-close

Set `JCODE_SERVERLESS_IDLE_CLOSE_SECS` in the gateway process environment and restart the gateway to close idle on-demand execution connections. For example, `900` allows 15 minutes of inactivity. Unset or `0` disables expiry (the default). The idle clock starts on attachment and restarts after the last live or recovered turn for the same tenant and session finishes. This closes the TCP connection, not the transcript: the application attaches again on its next turn. Older clients and persistent standalone workers are not expired because they can retry immediately on EOF. In a session with several environments, a persistent worker can therefore keep the session open.

### Hosted todo listeners

Link a session-owned background verifier to a coordinator todo using [waiting_on](HARNESS.md#resume-when-a-user-or-device-takes-an-observable-step). The hosted request streams its reply and can then wait for completion without another user message. The model is idle during the wait. The gateway releases the coordinator's session-hour reservation while parked and rechecks the allowance before resuming. Tool execution, explicit `bg wait`, active workers and continuation remain subject to normal metering.

* Only dependencies newly activated in this request count. An old card, an auth-only pause, an ordinary `wake` flag or a hosted swarm wait ID cannot open a turn. Completed, cancelled and impossible work does not subscribe.
* The coordinator subscribes before reading status. It rechecks task ownership and the stored receipt even when completion races the reply. Tasks ready together share one background notice. Each task ID can trigger once, even if linked to multiple todos. If a result is unavailable, the live coordinator receives an unverified notice, not a completion or an automatic retry.
* User input can interrupt the wait. Stop drops the listener with the original request, not necessarily the device process. A single one-hour window from the first parked reply bounds the request's listeners. Expiry reports an unverified result, not success. The verifier or device may have a shorter runtime limit.
* This is not a durable scheduler. It preserves the current session lease during rolling drain, never persists credentials for a future call, and does not restart a finished, stopped or lost turn.

### Hosted swarm coordination

The agent gateway binds the native `swarm` tool to the authenticated tenant and
root session, not a workstation daemon. A worker requires a live attached device
and stays pinned to that named environment across reconnects. It inherits the
provider route, runs with a restricted tool set, and consumes the same tenant's
session-hour allowance. At most eight workers per tenant per gateway run at once.
Completed, failed and stopped workers remain available for status and reports.
They do not count against capacity, and there is no lifetime worker count limit.
Only the coordinator can spawn, stop and wait. List, status and direct messages
are room-local. Cross-room targeting, model overrides and nested spawn are not
supported. A hosted spawn also inherits the attached workspace. Omit `model`
and `working_dir` and give the worker explicit paths in its instructions when
working in a subdirectory or separate worktree. The gateway rejects overrides
before creating a todo lane. Todo lanes use the normal worker link and mirror.

If `Promise.all` rejects in `codemode`, already dispatched calls can still
finish. The sandbox waits for their receipts within the original script
deadline. A missing result ends the group, not the hosted turn. The agent
receives the uncertainty and any available partial results. Check the original
effects before retrying anything. Do not repeat the whole group.

While a coordinator turn is attached, the gateway checks `owner: "worker"`
lanes on attachment, todo updates (including `codemode` and worker mirrors)
and worker exit. The local and hosted servers share the same dependency and
ownership rules. Ready lanes queue at the tenant limit and are checked again
when capacity becomes available. A manual `spawn` is not required. Assignment
is saved at launch, not on the first worker edit. A finished agent is not a
substitute for completing its tasks. Previously assigned lanes are not replayed.

Live todo snapshots include the room's worker statuses even when no todo text
changes. The client treats these as transient telemetry, not as durable task
progress. Ownership alone is not evidence that a worker is running.

While workers run, the gateway samples their current phase, elapsed time and
reported token counts once per second. Tool changes also refresh the row.
`worker_live` replaces the previous sample rather than appending to the turn's
event history. It carries no worker text, reasoning or raw tool arguments.
The daemon and TUI use the same status row as local workers. Older gateways,
daemons or clients fall back to `Running` or the current tool intent. Reconnect
with updated components to get the detailed row.

Membership, results, pending waits and offline coordinator notices live under
`<tenant>/swarms/`. A room lease prevents concurrent generations writing the
same journal. During an upgrade, a new turn waits for workers on the previous
gateway to finish and release the journal, then loads their results and queued
notices. This wait is cancellable and does not consume coordinator session hours.
A cold restart reports interrupted work rather than replaying
workspace operations. Active agents receive queue notifications. An offline
coordinator receives queued notices on its next turn, not an unsolicited billable
model call. Stopping a worker cancels its agent future, not already dispatched
external side effects.

### Reconnecting before the first submission

If a native client's required worker attachment, health check, or read-only
grant renewal hits a transient connection failure, the client keeps the original
turn locally for up to five minutes. For enrolled text chat the device is optional:
if only the reverse channel is down, the verified turn can proceed without a
workspace. A link or route change (`ip monitor` on
Linux, `route -n monitor` on macOS) wakes the client to check the configured
gateway's `/health` and required capabilities immediately. An event is a
hint, not proof of recovery. Bursts are coalesced, and the next fallback
starts at two seconds in case DNS is still settling.

The gateway can recover without a local network change. If no event arrives,
or the monitor is unavailable, the client checks after 2, 4, 8, then 16 seconds,
capping subsequent delays at 20 seconds. A successful probe permits worker attachment
for the same session and workspace. Stop interrupts the wait. A rejected
login or incompatible gateway does not trigger this reconnect loop.

If the wait expires, the TUI restores the unsent draft and attachments without
offering a model switch. This loop never issues a turn POST.

### Uploading a conversation on a slow connection

The gateway gives every request 15 seconds plus the upload time at 64 KiB/s.
For session turn and resume POSTs with a valid signed grant, each complete
16 KiB block can extend the deadline to 15 seconds from that block. This never
shortens the original deadline. Total time is capped at 15 seconds plus the
upload time at 8 KiB/s, or 527 seconds, whichever is less. The gateway still
checks the grant after reading the body and before dispatch.

If the official gateway explicitly refuses an incomplete initial upload, a
native desktop client can try once more with the same turn ID and request.
This requires the exact, complete HTTP 408 `body read timeout` response, no
observed work, and a matching local submission record. The client rechecks
the connection, capabilities, workspace and grant. Stop interrupts the wait.
A second refusal returns the unsent draft and attachments without overwriting
newer edits. Neither an arbitrary 408, a response inside a stream, a lost
connection nor a failed handoff permits this retry. For an uncertain outcome,
the separate turn-result and handoff protocols below apply.

### Live turn notifications

Clients that see `turns.stream.v1` use the response event stream without
opening a second `/progress` connection. Legacy gateways retain the snapshot
fallback. The gateway wakes the stream writer when the turn sequence changes.
It sends the first update immediately, batches bursts at 30 ms for legacy SSE
or 8 ms for [negotiated Form frames](FORM_WIRE.md), and flushes once more
before the terminal frame. An idle stream sends only its 15-second heartbeat.
A disconnected stream does not cancel the running turn.

Mid-turn user input wakes the submitting session's forwarder and then the
specific gateway turn's inbox. Each drains queued messages on wake, including
input queued before it started waiting. Confirmation and restoration of unsent
input are unchanged. Superseding a stale turn waits for its registration to
close, not just for a Stop notification, with the existing 15-second limit.

### Native inference retries

For vault-backed OpenAI and Anthropic calls, the gateway retries transient
transport and upstream service failures on the same account before exposing
model output. It makes up to three attempts per inference request, using the
local providers' backoff and bounded `Retry-After` hints. Stop cancels the wait.
Authentication renewal and quota failover remain separate routing decisions.

An automatically selected account stays eligible for same-provider failover
when you resume or split a session, or spawn a worker. Choosing a specific
account with `/model` pins that account, even if it was already selected.
Changing only the model keeps the current account policy.

Older sessions saved the account name without recording how it was chosen.
They stay pinned until you run `/model auto-account` in that session. This
keeps the current model and named OAuth login, and lets the gateway try other
eligible accounts if quota runs out. It does not enroll accounts or override
`provider.same_provider_account_failover = false`.

Only the failed inference is retried. Earlier tool rounds are not rerun.
The gateway buffers empty reasoning markers, reasoning items without summary
text, Persistent deadlines and time reminders until the first substantive
output. If the provider reports overload during setup, the gateway discards
that attempt's state and respects a bounded `retry_after` delay from the
stream. Once reasoning text, an answer or a tool call starts,
the gateway does not retry that stream. If the runtime reports `hosted
inference retries exhausted`, the client pauses rather than resubmitting
the whole turn. Check any completed tools before resending.

### Vault grants and model switches

The auth proxy binds credential reads and refreshes to the tenant and provider
in the signed grant. An `anthropic` grant covers that tenant's primary account
and numbered slots (`anthropic#2`, `anthropic#3`, etc.), not `openai`. A grant
for `anthropic#2` covers only that slot. The proxy returns **403** for a
provider mismatch and **404** for a missing slot within scope.

The 24-hour fixed grant lifetime is not a turn limit. During metered execution
the gateway issues a five-minute grant for the same tenant and authenticated
provider or slot before each routing, credential or refresh request. Stop or
completion ends this access, including for provider forks. A separately metered
swarm worker gets one fixed grant. Its one-hour deadline starts when the gateway
stages that grant, so setup and scheduling delays reduce the remaining runtime.
A worker that misses the deadline never starts. This does not extend client
grants or retry denials, refresh POSTs or inference.

Boot recovery only dispatches an unclaimed queue entry if its verified grant
scope exactly matches its requested provider, including any slot. The gateway
checks that proof again under the session lease. A request alone cannot
authorize even a fixed proxy grant. Legacy entries without proof stay readable
and untouched, and mismatched submissions are never queued for replay.

When `/model` changes providers, the native client uses a cached grant for the
new provider or requests one through a read-only exchange without uploading
logins. If an older client reuses the previous provider's grant, update the
client or reconnect with a fresh grant for the new provider.

With automatic switching enabled, another OAuth login may rank above the
one named by the client. If AuthProxy cannot renew that alternate before
the first model request, the gateway can use the original login if it is
still eligible in the same vault revision. This fallback skips metered keys
and never changes a manual account selection.

If AuthProxy cannot renew the submitting client's named OAuth login, the gateway
can ask the submitting native client to sync its current logins once over the
live turn stream. This covers a local refresh that superseded the hosted login.
The gateway waits for a newer vault revision and looks up the same account,
even if it moved to another slot. It does not resubmit the prompt, replay tools,
or switch to a paid API key. A general service outage does not trigger a sync.
If the login still cannot refresh, use `/login` or select another account with
`/model` before continuing.

### Subscription quota and account selection (`account_quota.v1`)

The gateway and native client rank eligible accounts by configured priority,
then known headroom. The last account to serve a request only breaks ties.
A weekly window by itself is valid. A missing report or window is not proof
of exhaustion or recovery. Manual selections stay pinned, and metered keys
need explicit pool membership for automatic use.

For each saved OpenAI login, the relay sends the original quota observation
time on sign-in and again on live turns. A newer successful ordinary-usage
probe or confirmed reset retires an older quota denial, not an independent
credential or transport cooldown. Equal times favor the denial. Headroom
expires after at most five minutes or the first window rollover. A dated
denial retired while the probe was fresh cannot return just because the
vault still has an old copy. Undated legacy limits require a fresh vault sync.

The capability advertises per-turn processing, not vault storage. Upgrade
the standalone AuthProxy too so sign-ins retain the observation through a
restart. Older readers still enforce the v1 unavailable deadline. Existing
relays drain on their original sockets. Start a new window with the updated
client to send live observations. Never use a cache refresh as a quota reset.

### Signing in while a native turn is running (`vault.live_routes.v1`)

An upload replaces the account snapshot for the whole tenant. After checking
the credential revision, the gateway reserves the provider and account key
used by the turn, including the source that authorizes automatic failover.
Workers share those reservations. A second sign-in that would remove or
duplicate one of these identities gets **409 before import**. Sync the active
logins or wait for their turns to finish, then retry **sign-in**, not the prompt.
Read-only grant renewal and same-identity updates in place still work.
For legacy credentials without stable identities, writes wait until the turn
finishes. No credential is copied into a reservation or merged back after logout.

Malformed routing or OAuth metadata returns **400 before import**, not a
retryable upstream error. A sign-in that uploads logins needs confirmation
from the proxy of the imported count and every submitted slot. A failed or
unconfirmed write returns **502 without a grant**. The gateway never repeats
the write. If confirmation was lost, check the saved login state first.

The auth proxy tracks the original upload separately from a subsequently
rotated OAuth login. On reorder, it carries the rotation to the new slot only
when both snapshots uniquely identify the same provider and account for that
tenant and both original token fingerprints match. A new login replaces the
old one. Imports wait for that tenant's in-progress renewals to commit even
if the requesting gateway disconnects. This requires the updated standalone
auth proxy, not just a gateway roll.

During a mixed rollout, `vault.live_oauth.v1` on the gateway means it checks
the **private proxy's** `oauth_reorder_v1` flag before moving an in-use OAuth
login. An older proxy can only preserve a renewal in the same slot. The gateway
therefore returns **409 before import** for such a move, or **503 before
import** if it cannot establish the previous mapping. This also covers pending
handoffs. It never changes the requested primary account to make a swap work.

If a client sends only the access credential for an active OAuth login, even
an in-place upload could discard its renewal. The gateway returns **409 before
import** unless the proxy's authenticated `oauth_slots_v1` list shows that the
previous slot had no renewal data. Older proxies cannot confirm this. Sync the
complete login or wait for the turn to finish. API keys and read-only grant
renewals do not require OAuth metadata.

Gateway generations must share the tenant volume and support advisory file
locks. A one-use handoff carries the reservations until admission or expiry.
Turns already running on pre-capability gateways do not acquire reservations
retroactively. This guard does not override quota, policy or revocation, and
does not make an unknown tool outcome safe to replay.

### Worker-backed model inference

The agent gateway supports `worker_inference.v1`. Anthropic and OpenAI keep
native vault routing. For other explicit providers, or auto selection without
an Anthropic/OpenAI credential, the CLI exchanges an empty grant request and
uses the same provider factory as local mode. The agent runs on the gateway
and streams inference through the submitting worker. Agent-native providers
keep ownership of their own loop. Provider secrets and private endpoint
configuration stay on that client, which must keep running. Changing the
active tool workspace does not move inference to that workspace.

Upgrade the gateway before the client. Old clients cannot delegate inference.
A Gemini-only upload from a legacy client is rejected at exchange rather than
issuing an unusable Anthropic grant. Run `python scripts/serverless_inference_canary.py
target/selfdev/jcode` to exercise the real CLI, gateway and reverse worker with
fixture account, Gemini and OpenAI-compatible HTTP endpoints.

A fresh, unpinned launch can use the already authorized Cloud OpenAI or
Anthropic primary without importing a device login. Explicit provider choices,
private endpoints and existing sessions keep their original routing.

### Rejoining a running worker inference (`inference.jobs.v1`)

When both sides opt in, the submitting device runs a model request independently
of its worker socket. On transport loss it retains the job for up to 30 seconds.
The desktop verifies the original turn is still live and reattaches with its
current authenticated grant. The gateway requires the pinned tenant, session,
turn, provider, workspace and device offer. A fresh attachment, even from the
same device, cannot take over. An older peer keeps the original stream protocol.

The gateway sends the job ID and last contiguous event number, not another
model request. The worker replays only the missing suffix. If an SDK callback
was already handled, only its answer can be sent again. The gateway continues
watching the connection while the tool runs. Stop, an expired job, a changed
binding, a sequence gap or a full journal cannot start a replacement request.
One attachment retains at most 16 jobs, 8,192 events and 8 MiB per job, with
32 MiB total for serialized events.

The tenant's turn checkpoint fences repeat attempts. `inference/<session>.json`
records the latest negotiated turn, bounded job cursors and counts, without
prompts, callback data or credentials. Neither file authorizes a fresh provider
request. A process restart is not a socket repair. If the result is unknown,
check the original workspace before continuing.

Use `python3 -B scripts/serverless_inference_canary.py /path/to/jcode
--expected-revision <short-sha> --disconnect-worker` to cut a real loopback
worker socket after Gemini accepts the first request. The canary verifies the
provider call count and the durable reattachment. Add `--worker-outage-seconds 18`
to keep rejecting worker upgrades after the cut. The submitting client keeps
checking while the original turn is live, with retry sleeps capped at two
seconds for worker inference. Use `--client-binary <path>`
without fault injection to exercise an older client or gateway.

## Runtime identity and planned upgrades

`GET /health` with `runtime.upgrade.v1` separates the deployed `revision` and
`semver` from the inclusive `min_protocol` to `protocol` range and the
`checkpoint` format. Clients offer their highest connection protocol in
`X-Jcode-Connection-Protocol`. Missing means v1. The v2 gateway still accepts
v1. A different build, including a rollback, is not a reason to update a client.

During a roll the status line shows the current and target builds, the target
minimum and what the turn is waiting for. These notices are not transcript
messages, execution evidence or authorization to retry. A turn moves after a
settled tool round, not during a model stream or a running command. Temporary
blockers are checked again at later boundaries. A lost tool receipt, incompatible
checkpoint, insufficient grant lifetime or missing resume route leaves the work
on the existing owner. Do not resubmit an uncertain turn. Check the original
session and its result instead.

A client below the required protocol gets upgrade or rebuild instructions at
preflight or a direct **426 Upgrade Required** before new execution. Stop and
result lookup remain available. See [Cloud client updates](UPDATE_CHANNELS.md#cloud-protocol-updates)
for eligibility and how to opt out.

## Mid-turn handoff (`handoff.v1`)

Updated clients automatically negotiate handoff for worker-backed turns. At the
end of a complete tool round, a draining gateway saves the typed session in its
tenant directory and returns a one-use receipt instead of a partial answer.
The client reconnects the same execution environment and posts the same turn
ID, byte-identical request body and grant to `/v1/sessions/<id>/resume`. The
gateway checks the receipt, original body digest and exact authenticated
provider (including any `#slot`) under an exclusive per-session file lock.
A different scope returns **409** without consuming the receipt, so the
original scope can still resume. Receipts predating the scope check use a
fixed proxy grant without renewal, even after another handoff.

The gateway runs the saved request, not a reinterpretation of
the client's options by the new generation. Legacy receipts can omit the
feedback and rate-limit retry opt-ins. Those options stay off if the original
gateway did not record them. The gateway restores the tool results without
adding another user message. The final leg commits the transcript and sums
provider usage across legs. Each generation meters its own session hours.

This requires shared storage supporting exclusive file locks and atomic rename.
Older clients and servers drain naturally. A model stream or tool in progress
is not interrupted. Only turns admitted before the drain can yield. If a
fallback route sends a new turn or resume to an already draining gateway,
that leg finishes there instead of handing itself back after each tool round.
A selected workspace that cannot move, active swarm, pending wait, live
background task or queued interrupt defers migration. The old gateway keeps
enrolled laptops available to eligible pre-drain turns while a separate link
serves the new front. A negotiated `handoff.workspace.v1` continuation uses
`workspace-resume` or `scoped-workspace-resume` with fresh account verification
and the original grant, scope and expiry. A checkpoint never selects a laptop
or transfers credentials. Claimed tool IDs remain claimed across generations.

Direct phone streams can opt into `handoff.mobile.v1` on protocol v2. A complete
terminal receipt authorizes one `/v1/mobile/resume` with identical message bytes,
turn ID, account and grant. The successor verifies the session directory and
executes the original prepared request with the original clock. Each later roll
requires a different receipt. A truncated stream or repeated receipt permits
only result lookup. A linked GitHub envelope, voice request, detached 202 turn
or inbox submission stays on its owner. A phone app upgrade uses the app store
or TestFlight, never a binary supplied by a gateway.

A turn also stays on its current generation if the client grant no longer
covers the two-minute reconnection window, even if the gateway can still
run inference. If the client
disconnects or a continuation fails, do not retry the original prompt
automatically. Receipts expire after two minutes. An accepted continuation is
not crash-replayed from the original prompt. This is planned migration, not
exactly-once crash recovery.

## Recovering a disconnected turn stream

`X-Jcode-Turn-Result: v1` on a streaming response permits read-only recovery
on transport failure, early EOF, or 60 seconds without a complete line (the
gateway normally sends a heartbeat every 15 seconds). The client uses the
original tenant and provider to GET `/v1/sessions/<session>/turns/<turn>/result`.
It may renew an expired grant without uploading credentials or changing routes. While
offline it waits for connectivity without spending the online retry budget.
It also rechecks the gateway every 20 seconds in case public probes are
blocked. Conversely, public sites can be reachable while the gateway is not.
While the desktop still owns the original worker and is following the turn,
transport failures back off to 15 seconds rather than ending supervision.
Stop interrupts the wait. A result GET allows five seconds for headers and
between body reads, with a two-minute ceiling for a progressing transfer.

A 202 carries cumulative live progress by default. On a lost stream, a native
relay can request `X-Jcode-Progress-From: <event-count>:<text-bytes>` on
`/result`. Count only complete SSE or Form frames for the current leg, using UTF-8
byte offsets. Only a 202 with a single exact echo of this header contains
the unread suffix. The worker map and other display state are still complete.
Old owners and invalid or ambiguous offsets return the full snapshot without
an echo. Never add that prefix twice or carry offsets across a handoff.

Worker activity updates replace the current plan card. Once work has been
observed, an obsolete card can become an empty text event. Count its slot
but add no text bytes. This keeps old stream cursors and tool metrics valid
without retaining or retransmitting every copy of the plan. The gateway
releases the cloned snapshot before writing its response. A stalled
progress reader times out without stopping the executor.

`native.after_turn.v1` on a gateway protects this contract across rolls. It
does **not** grant permission to send. After a stopped turn, the phone needs
an authenticated `after_turn_id` on that chat's blocked continuity view.
Only a **new** message and UUID may follow it. Supply the exact attempt and
the committed revision, if any, to `/v1/mobile/native-turn`. The gateway
checks both under the turn lease, including handoff and duplicate fences.
It does not import an unfinished prompt or partial tool round. Check the
original workspace before asking for work that might already have run.

When the reverse worker disconnects, the desktop can check `/progress` with
`X-Jcode-Progress-From: probe` while streaming or after a result transport
failure. The failure itself never authorizes a worker upgrade. The probe
returns the sequence and, when work was observed, `committed: true`, without
replaying accumulated events.
The probe neither replaces the original streaming response nor suppresses a
handoff. A legacy full snapshot is also valid evidence, not new UI events.

If the original execution connection closed, the client can reconnect the
same device for subsequent tools, but only with the original session,
workspace generation, gateway and grant scope. It never redispatches a tool
whose outcome is unknown.
A 200 returns the latest committed answer and served account only
when the session and turn IDs match. A missing or superseded result, an
expired grant, or an unsupported gateway leaves the outcome unknown. This
lookup never resubmits the prompt or authorizes handoff.

When the executing gateway sees a failed stream write or a matching result
lookup before the tool boundary, it finishes that leg in place. Otherwise the
one-use receipt would have to travel over the lost stream. Ordinary progress
polls and lookups for other turns do not suppress handoff. A disconnect after
the gateway has already yielded can still leave an unclaimed receipt until
expiry.

## Why a hosted turn stopped

An empty output is a valid tool result. A lost connection or an expired wait
after dispatch is different: the gateway may not know if the tool ran. In a
live hosted turn that is a tool error, not a turn failure. The agent gets the
error under the original call ID. Calls not yet started in the same response
are marked **not run** so the agent can reconsider them. The gateway neither
reissues the command nor restarts the turn. A stopped agent or a closed
inference callback cannot use this path.

A **cause** explains what failed. A **receipt** tells you whether an action
might already have run. For example, a video preview can fail after a file
was written. Jcode won't send the prompt again automatically because that
could repeat the write. Check the file and ask Jcode to continue from the
last completed step. An **unknown outcome** is different: verify the effects
in the original workspace before asking for anything that might repeat them.
Only an explicit **not sent** notice confirms the request never started.

For Codex frame previews, an unavailable decoder for a tool result or an old
clip no longer stops the chat. Both the model and the user get an omission
notice. A new direct attachment still requires a successful preview. Video
decoding happens on the submitting computer, not the gateway. That computer
needs FFmpeg 6 or newer with both ffprobe and ffmpeg on PATH and fd support.

The local daemon's debug session row can include `last_turn_failure` on an
idle, unchanged conversation for up to 30 minutes. Look at `category` (for
example `not_replayable`), `hosted_cause` (for example `{"video":"decode"}`),
`http_status` (the outer gateway status) and `age_secs` separately. Only
recognized messages get a cause. A status alone never establishes whether
work ran. Neither this record nor the phone notice copies arbitrary error
text or authorizes a resend.

## Continuing locally after a terminal failure

When the terminal offers **F2**, it can reopen the same saved conversation in a
fresh local daemon. Wait for the switch confirmation. F2 does not resubmit your
prompt. It asks the model to continue the unfinished work, check prior tool
results and verify uncertain actions first. Unsent text and attachments stay
in this window's composer. The serverless badge disappears, and the provider,
model and account indicators reflect the local route.

Another active turn, a pending retry or queued input can block the switch.
If the saved request or route can't be confirmed locally, Jcode stops rather
than sending on a different account. Check the transcript and use `/model` or
`/login` to repair a missing route. If delivery is uncertain, check the
session before retrying. Switching runtimes does not undo completed work.

## Rolling a production gateway

Use `scripts/serverless/jcode-serverless-roll`, not a restart or an in-place
binary replacement. This is for **existing generation hosts**: Caddy connects
to `127.0.0.1:8788` via a generation-tagged TCP nat OUTPUT REDIRECT, which can be scoped to the Caddy uid. Root probes resolve the redirect target first. The top redirect must point to one `jcode-serverless-gen<ID>.service`
with `--bind 127.0.0.1:<port>`, a matching `-switch.service` and a matching
`/usr/local/libexec/...-switch` script. The existing switch must insert only
its own rule on start and remove only that rule on stop. The operator must
review these root-owned templates before first use. The tool clones them with
a new generation ID, port and versioned release path. Keep credentials in the
shared environment file, not inline. Only a revision `version.conf` drop-in
is supported. Upgrade the auth proxy first if required by the release.

Generation units must use `Wants=jcode-auth-proxy-parity.service`, never
`Requires=`. With `Requires=`, any proxy restart (for example by needrestart
after unattended upgrades) stops every generation and its switch, dropping
in-flight turns and routing Caddy to the legacy gateway. This happened on
2026-12-19 when the restarted proxy pointed at a missing release directory.

Generated switch units require `/usr/bin/curl` with `--retry-connrefused`.
On automatic restarts, systemd can start the switch before the gateway binds.
The switch waits for its own private health endpoint with bounded retries,
then runs the original generation checks before changing the route.

`After=` only orders units started together. A previously drained gateway can
restart by itself. Its switch must rejoin **below** newer redirects, never
prepend itself. Rolls allocate increasing private ports. `ordered_switch` in
the roller preserves this descending fallback order under a separate switch
lock shared by start and stop. It refuses unfamiliar or unordered redirects.
When upgrading a host, apply `ordered_switch(script, port)` to **each** reviewed
retained switch under the roll lock, not just the newest template. Validate
with `sh -n` and atomically replace only the scripts, preserving root ownership
and mode. No gateway restart is needed. If the wrong generation already leads,
verify the last approved revision and its health first, then remove only the
misplaced switch and start it again with the ordered script. Check the first
8788 redirect, both original PIDs and public revision before and after rejoin.

Install once as root on the gateway, from the repository root. Replace
`GATEWAY_GROUP` with a dedicated group of the gateway service. The gateway
needs write access to the request file only, including under systemd sandboxing.
The path unit observes a timestamp change, never reads the file contents and
requires no sudoers permissions. Use Python 3.9+, iptables, ss and flock.

```sh
install -m 0755 scripts/serverless/jcode-serverless-{roll,retire} /usr/local/sbin/
install -m 0644 scripts/serverless/jcode-serverless-roll.{service,path} /etc/systemd/system/
mkdir -p -m 0700 /etc/jcode-serverless
cat >/etc/tmpfiles.d/jcode-serverless-roll.conf <<'CONF'
d /run/jcode-serverless-roll 0755 root root -
f /run/jcode-serverless-roll/request 0620 root GATEWAY_GROUP -
CONF
systemd-tmpfiles --create /etc/tmpfiles.d/jcode-serverless-roll.conf
systemctl daemon-reload
systemctl enable --now jcode-serverless-roll.path
```

For each release, verify the artifact against a trusted checksum or signature
**before** unpacking it into a fresh root-owned, non-writable-to-others
`/opt/jcode-serverless/releases/gen-<next>/` directory. The tool executes its
`jcode --no-selfdev --no-update --version` as root. Use the exact Git revisions
reported by authenticated status and the new build (7 to 40 lowercase hex
digits). Approve that one transition atomically. Example with shell variables
`current` and `next` set to the reviewed revisions:

```sh
printf '%s %s\n' "$current" "$next" >/etc/jcode-serverless/roll-next.tmp
mv /etc/jcode-serverless/roll-next{.tmp,}
systemctl start jcode-serverless-roll.service
journalctl -u jcode-serverless-roll.service -n 10
```

Bootstrap with the service directly. Each new generation defaults
`JCODE_RELOAD_CMD` to touch the request file, so subsequent authenticated
`POST /v1/admin/reload` calls can replace the `systemctl start` step. A 202
only acknowledges dispatch. Verify the service result separately. Request
URLs and tags never select executable code. A stale approval fails the current
revision check. Remove `roll-next` to withdraw approval. No token on the
command line is needed: the tool takes `JCODE_ADMIN_TOKEN` from the old
process environment and never logs headers or tenant status bodies.

The candidate starts with `JCODE_SERVERLESS_RECOVER_INFLIGHT=off` to prevent
duplicate turns. Checks cover the loopback listener and PID, recovery setting,
zero resumed turns, retained capabilities plus `handoff.v1`, `handoff.guarded.v1`
and `handoff.delivery.v1`, anonymous admin denial and authenticated revision.
Only **new TCP connections** switch. Install the updated roll tool before the
first guarded upgrade. After verifying the active redirect, the tool sends an
authenticated `POST /v1/admin/drain` only if the old gateway also advertises all
three capabilities. For a versioned pair the controller verifies overlapping
protocols, matching checkpoints and runtime identity against authenticated
status. It includes only the resume routes advertised by the verified front in
the target and requires an exact echo. Never infer mobile or workspace support
from v2 alone. On failure, undrain the predecessor and verify the restored front
before reversing the target. Legacy drains have an empty body and require a v1
bridge. Unguarded senders finish in place. The tool rechecks the route and never
restarts the old gateway. Install the
updated retirement script alongside it so the retirement timer shares the
cutover lock and skips a rollout in progress.

During a roll, the session lease is shared but live progress and the reverse
worker belong to the executing process. On Linux, cooperating generations
with the same dedicated service UID, network namespace and tenant volume
can pass an already authenticated connection to that exact turn. This uses
an abstract Unix socket and descriptor passing, not a public redirect. Keep
`AF_UNIX` and `SCM_RIGHTS` available. No prompt, grant, or client-chosen
destination is forwarded. The route disappears with its executor.

Use authenticated `GET /v1/sessions/<session>/turns/<turn>/progress` for a
passive check. `/result` is for a lost response stream: polling it can disable
that stream's cooperative handoff. Only a reconnecting worker sends the
original `X-Jcode-Turn-Id` on `/worker`. The owner checks the submitting
worker's identity, device, workdir and capabilities, and refuses to replace
a connected worker. A missing route (including a pre-upgrade owner) is not
proof that a tool failed. Never resubmit a turn to recover its connection.

A forwarded read that races completion receives a retryable error, never a
worker rejection or a partial terminal receipt. Retry only the read. Explicit
Stop targets the exact live registration. For older owners, the front uses the
same verified private listener and session lease checks as Mobile, with an
empty, single-hop cancellation request. An unconfirmed Stop is not proof
that a running tool stopped. Already dispatched tools may have completed.

A resumed native UUID stays visible during execution under its lease, but
has no queue identity or grant for boot dispatch. A missing injection event
at the desktop is not a rejected input, even if the daemon ACKed it. Check
held drafts with Ctrl+S in an empty composer before sending anything new.

To let Mobile reach an existing turn across a cutover, install the new
roll helper **before** the first upgraded gateway. On Linux it rebuilds
`JCODE_SERVERLESS_PHONE_PEERS` from running, verified private generations
(PID, process start, loopback port, listener descriptor and socket inode).
Don't copy old pins or configure client addresses. This route requires a
loopback gateway with recovery off, shared tenant storage and read access
to the peer's `/proc/<pid>/{stat,fd,fdinfo}`. For a Mobile front the helper
requires `mobile.owner.v1` on the candidate, plus every retained capability.
It must pin the current listener and all live `genroll` predecessors, including
draining ones, and verify the same set again before switching. If a live
owner is unverifiable or the set changes, stop and inspect the units. Do not
restart an owner or discard a pin to force the switch.

Only the exact exclusive session lock holder is eligible. Its identity and
lock are checked again after connecting and before any grant or input is
sent. This is a single local hop using the existing tenant grant. Old
owners can finish without upgrades. The front filters their progress
responses too. A missing pin, lock or executor leaves the draft on the
phone. This route never attaches a worker or recovers an abandoned turn.

For Direct Cloud (`session_exec-`), the session list, attach and history
use the unfinished, tenant-scoped checkpoint only while the session lease
is held. A new front can read live progress and forward a follow-up once to
the original executor. An unavailable owner is not a missing turn. Do not
replay a POST after a lost acknowledgment. Completed results still require
the matching turn ID on the shared transcript. To rehearse with two actual
Linux binaries and a loopback-only model, run:

```sh
python3 -B scripts/serverless/mobile_owner_canary.py NEW_BIN NEW_REV --previous OLD_BIN OLD_REV
```

The default simulates a lost phone stream. The original owner finishes the
turn while the new front forwards a follow-up. A targetless drain uses an
empty POST body, not `{}`. When both binaries advertise `handoff.mobile.v1`
and compatible checkpoints, also run the same command with `--round-trip`.
It holds each model call until the phone observes the runtime notices, moves
the turn to the candidate and back, and checks that altered requests and stale
receipts cannot replay work. It verifies the original turn clock, model history
and final transcript. Both modes use disposable local stores and never change
production routing.

Before exposure the private service has a temporary restart guard. Disabling
checkpoint recovery does not disable the native inbox scan. A failed start
or probe can leave work running even if no turns were resumed at boot.
The helper only stops a started candidate when it verified an idle non-inbox
process and rechecked the original route, listener and PID. Otherwise it
keeps the private unit disabled for boot, with `Restart=no` and no forced
restart statuses. It removes the unused switch artifacts, not the worker.

For a retained candidate, pause further rolls. Check the original public
route, the private unit's PID, listener, journal, `DropInPaths` and effective
restart policy. Under the rollout lock, confirm inbox recovery has settled,
no established clients or pinned rooms remain and authenticated status
shows zero active turns and an empty `active_workers`. Treat missing evidence
as busy. Let normal retirement finish or stop only that verified idle unit.
Once inactive and unreferenced, remove only its leftover service file and
`<unit>.service.d/roll-private.conf`, run `systemctl daemon-reload` and
recheck the route before retrying. Do not delete tenant data or other drop-ins.

After exposure, rollback undrains the old port if necessary, verifies health,
disables the new switch and verifies the original route. Both processes stay
up for their connections. Only after verifying guarded handoff on the restored
front and rechecking the PIDs, listener and route does the helper request a
cooperative drain of the rejected gateway. If the reply is lost, inspect both
statuses rather than repeating the request. If rollback fails, inspect the top 8788 rule and both
services immediately. For manual reversal while the old gateway still exists,
authenticate an empty `POST /v1/admin/undrain` on its private port (unless
legacy), verify status, then `systemctl disable --now <new-unit>-switch`
and recheck authenticated status via the public gateway. Do not remove or reuse a generation
until its connections, turns, workers and pinned rooms have finished.

Offline test: `python3 -B scripts/serverless/test_roll.py` uses temporary
units and simulated processes, HTTP responses, systemd and firewall rules.

### Verify the turn, not just the listener

Before approving a gateway, run this on the build host with the exact binary
that will be checksummed and staged. Set `next` from the reviewed clean source
revision, **not** from the binary. A source-only builder may not have Git
metadata. If `--version` is unknown or stale, rebuild with the Git metadata
from the isolated checkout. Do not relabel a binary with a runtime override.

```sh
python3 -B scripts/serverless_inference_canary.py /path/to/candidate/jcode --expected-revision "$next"
```

The isolated CLI, reverse worker and gateway must
return a real file receipt, a search result from the restored conversation
with nonzero active history, a worker status report with a successful round
trip, and a previous-session result belonging only to the test account.
The latter uses matching session IDs across accounts plus gateway-local and
external decoys. A final HTTP 200 alone can hide a broken tool.
The fixture also checks that attaching an already bound worker does not try to
switch models. It does not exercise real provider credentials or account limits.

After the public checks, count terminal receipts on **one** generation. Run
the following on the gateway host with a reviewed copy of the script. Set
`unit` to the actual gateway service, not the switch, and `since` and `until`
to UTC timestamps. Repeat for the previous unit separately during drain.

```bash
set -o pipefail
journalctl --no-pager -q -u "$unit" --since "$since" --until "$until" -o cat |
  python3 -I scripts/serverless/turn_outcomes.py
```

The report emits fixed categories and counts only. Empty or malformed windows
return nonzero. `--ledger` accepts raw `gateway-turn-log` JSON lines instead.
Those files mix generations and stop appending at the per-session size cap.
Never add journal and ledger counts together. A turn that is still running
has no terminal receipt. Compare like traffic and client versions over a full
cycle of the affected job, not the first few minutes after a switch.

* Keep explicit cancellations, rejected logins, usage limits and unresolved
  execution separate. A 409 is not a cause. Do not repeat an uncertain tool,
  script or inference to test whether it ran. Verify original receipts first.
* `unknown_tool_worker_promotion` means the **device** moved a command into
  its background manager. The gateway received a handoff, not an exit. Check
  that original device for the result. A legacy worker can return a device
  handoff at 600,000 ms. When policy allows, the gateway checks the original
  socket for consistent status and complete output. A successful background
  wrapper is **not** evidence of exit zero. If the socket changes or the
  output is clipped, a later wait can report `unknown_tool_no_receipt`.
  Inspect the original work. Do not start it again to get a receipt.
* For future long commands, update and reconnect the execution worker first.
  Look for `bash.terminal.v1` on the **worker**, not just gateway health.
  On supported Windows builds the worker starts the shell suspended, enrolls
  it in a private Job Object and then resumes it. A confirmed hard timeout
  requires an empty job. A normal exit preserves independent detached work.
  A gateway update alone cannot enable this on an older worker.
* `lost_inference` includes a model connection lost before the final
  reply and a model reply deadline. A generic post-dispatch error remains
  `unknown_turn`. Neither category permits automatic replay.
* `openrouter_max_cost` and `openrouter_output_reservation` describe
  rejected reservations, not an outage or a confirmed charge. Check credits
  and the output limit on the model device. For maximum cost, also check
  the size of the input.
* `committed_openai_https_eof` means the HTTPS stream ended before its
  completion marker on a turn already marked non-replayable. It does not
  identify which connection failed or prove a tool ran. Check the original
  receipts and do not repeat the turn automatically.
* `model_id_or_access` means the worker could not find the requested model
  or the selected login lacks access. Check the exact ID with `/refresh-model-list`
  on the model device. This does not establish a plan or login failure.
* `account_quota_exhausted` is the selected account’s specific quota denial,
  not a generic provider rate limit. Check `/account` for limits and reset
  times. The report does not authorize switching accounts or repeating a turn.
* For `model_plan`, refresh the signed-in model list with
  `/refresh-model-list` and select a supported model with `/model`.
  For `account_cooldown` check `/account`. For `login_renewal_unavailable`
  check the selected login with `/login`. Unavailable renewal is not proof
  that the provider rejected the credentials.
* `organization_policy` is an explicit Claude OAuth denial. Repeating token
  renewal is not a fix. Use an authorized login or contact the administrator.
* A worker disconnect near a proxy cancellation is a correlation. To attribute
  it, record the executor generation, delivery phase and disconnect reason on
  the same operation. Do not log headers, prompts, tool inputs or raw errors.
* Compare upstream rejections per inference round separately from failed
  turns. Count accepted repairs by reason on the exact turn and route. Two
  adjacent requests, even for the same model, need not be a retry pair.
* Roll out matching native clients to test idle shutdown, worker-side command
  handling and scheduled review suppression. A new gateway does not upgrade a
  connected client. The first denied review should remain visible. Verify that
  manual prompts, a changed login or another task can still run immediately.

### Protect the proxy and check for a lost route

On Ubuntu hosts with `needrestart`, install the restart policy alongside the
retirement script. It keeps stale-service notifications and defers automatic
restarts only for the shared parity proxy, gateway generations and switches.
**Schedule the deferred security maintenance** using a controlled proxy
handoff and rolling gateway upgrades. Do not restart the fleet in place.

```sh
install -m 0644 scripts/serverless/needrestart-jcode.conf /etc/needrestart/conf.d/90-jcode-serverless.conf
DRY_RUN=1 /usr/local/sbin/jcode-serverless-retire
```

Verify the printed port against the first 8788 redirect. The retirement job
shares the rollout lock and can skip a run while it is held. Both newly
retired and day-old releases must be free of references, including systemd
drop-ins under `/etc` and `/run`, local wrappers, symlinks and running
executables. A stopped gateway is not proof that its switch is obsolete.
Test changes offline with `python3 -B scripts/serverless/test_retire.py` and
`prove scripts/serverless/test_needrestart.t`.

**A public `/health` 200 is not enough.** If the redirect disappears, the
legacy listener can still return 200 while lacking `account_routing.v1`
and `turn_context.v1`. Check the capabilities and authenticated
`/v1/admin/status` over fresh public TLS connections. Require the approved
revision, `draining: false` and anonymous admin denial.

If the proxy cannot start, inspect its effective `ExecStart` and drop-ins.
Restore only the approved, independently checksum-verified release at its
immutable path under the rollout lock. Never reset the vault or start a
second writer. Confirm one vault lock holder and rejection of requests without
a grant. Probe the approved private generation before restoring **only its
switch**, then repeat the public checks. Keep boot replay off. Reconcile
interrupted sessions with live workers, saved results and any local fallback
before continuing unfinished work once. Never blindly resubmit tool calls.

### Small gateway host headroom

For a 2 GiB Ubuntu gateway with modular zram, zstd support and **no other
zram manager**, `scripts/serverless/jcode-serverless-zram.service` enables
1 GiB of compressed swap at boot without a swap file. This is a burst buffer,
not extra physical RAM. Check `free -m`, `zramctl`, `/proc/pressure/memory`
and `df -h /` before a roll. Defer the roll if the host is already thrashing.
Never reset an existing device or force `swapoff` under pressure.

```sh
cd scripts/serverless
install -m 0644 jcode-serverless-zram.service /etc/systemd/system/
systemctl enable --now jcode-serverless-zram.service
systemctl is-enabled jcode-serverless-zram.service
swapon --show
```

If `telemetry_usage_outbox` grows, compare its file count and free space
over successive five-minute intervals from the active runtime home:

```sh
df -h .
python3 -I -c 'import os; print(sum(f.name.endswith(".json") for f in os.scandir("telemetry_usage_outbox")))'
```

Check [receipt ingestion and expiry](../telemetry-worker/README.md#d1-size-self-defense)
before trying to free space. Only a matching durable receipt releases a
pending report during replay. Expired reports stay on disk for inspection.

For daily log compression, check the user and both log paths in the cron file first.
The log owner must be able to see gateway file descriptors with `fuser`.
Requires Bash, psmisc, util-linux, zstd, gzip and GNU coreutils. No gateway restart
is needed. Never compress tenant sessions or the durable telemetry outbox.

```sh
install -m 0755 jcode-serverless-compact-logs /usr/local/libexec/
install -m 0644 jcode-serverless-compact-logs.cron /etc/cron.d/jcode-serverless-compact-logs
```

Long-running gateways switch logs on the first write of each new local day.
If the new file cannot be opened they keep writing to the previous file and
retry on the next write. Older generations can still hold their startup log
open until retirement. Do not truncate it or force a disconnect.

The job skips today's file, open or recently written files and files up to
1 MiB. It compares decompressed bytes before replacing a closed log and keeps
its modification time. `jcode-YYYY-MM-DD.zst.log` keeps the normal `jcode-*.log`
seven-day expiry rule. Use `zstd -dc` for these archives, not a plain text reader.

Before each file, the job requires more than twice its size plus 128 MiB
of free disk. Above 512 MiB `MemAvailable` it can run without kernel pressure
metrics. Between 320 and 512 MiB it also requires `/proc/pressure/memory`
to show `some` avg10 of 0.00% and avg60 below 0.50%. At or below 320 MiB it
defers. Each compression or verification process is limited to 32 MiB of
address space. A failed comparison leaves the source file in place.

The second entry is for the host daemon, not a tenant. It passes `--memory`
on the log owner's `$HOME/.jcode/logs/memory` directory. It only archives past
UTC dates of `server-runtime-memory-` and `client-runtime-memory-` diagnostics.
The `.gz.jsonl` suffix preserves the daemon's existing count-based rotation.
Use `scripts/analyze_runtime_memory_log.py` from this revision or `gzip -dc`
to read these archives. Omit this entry if other readers require plain JSONL.

Remove the cron file to suspend compaction. To disable zram for the **next**
boot, run `systemctl disable jcode-serverless-zram.service` without `--now`.
