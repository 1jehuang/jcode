# Keeping the original serverless chat

The hosted turn, the computer running workspace tools and the phone's relay
to that computer have independent lifetimes. Losing a client is not a
cancellation. Open the **original computer chat** on the same account. Do not
start a Cloud chat to retrieve a reply.

## What to expect

* **The agent is answering.** A hosted model can finish without a computer.
  Mobile follows the active turn in its original tab, then reads the saved reply.
  A draining gateway may report activity without live text. Wait for the commit.
  A stale preview, an offline badge or a missing stream is not a result.
* **The agent needs files.** When the computer is lost and a call definitely
  did not run, the agent gets an environment-loss result. It can continue with
  text, wait for that computer, or explicitly call `env action=sandbox` by
  itself for work suitable for a separate workspace. Check the selection and
  checkout first. No local files, unpushed commits, unsaved edits, credentials
  or running processes move to a guest. If the task needs that computer, wait.
  Never silently select a different one.
* **A dispatched tool lost its result.** The computer can finish a write and
  disconnect before confirming it. The live hosted agent gets an error for
  that call, skips any remaining calls planned in the same response, and
  continues in the same turn. It can check the original file, job or service
  and work on independent steps. Jcode does not automatically repeat the call.
  You don't need to send “keep going.”
* **The turn itself stopped.** If the agent also lost its inference connection
  or was stopped before it could finish, the gateway may not have a final
  answer. Follow any [review warning](DESKTOP_RECONNECT.md#acknowledging-a-tool-with-an-unknown-outcome)
  in the original chat. Reconnecting doesn't undo a write or retry a command.
* **The reply finished.** When the computer is offline and the hosted session
  is ready, send a follow-up in place, including photos, files or a voice
  transcript. Mobile sends video frames without audio. Stop, model switch,
  computer selection and borrowed computer shares aren't available on this path.
  A phone follow-up needs explicit sandbox selection for workspace tasks.
  While the computer is live, its ordinary relay and delivery receipts apply.
* **The chat is still loading.** On a supported runtime, Send starts an upload
  without waiting for the history page. Once Mobile shows that the runtime
  queued the message, the phone can disconnect. The gateway will check the
  route and wait for the previous reply to commit. Sending is not a receipt.
* **The phone is checking delivery.** Keep the draft. Mobile checks the exact
  turn ID without resubmitting. A new draft is not erased by an old response.
  **Create Cloud copy** uses the last computer sync, which may be stale. It
  creates a different conversation, not a recovery of the running one.
* **The desktop returns.** [Reopen the original chat](DESKTOP_RECONNECT.md).
  With a matching local submission record, the daemon can append a verified
  missing answer and subsequent phone exchanges once. It does not merge
  divergent histories or infer delivery from similar text. Startup hints
  describe local interruption, not proof that a hosted turn stopped.

This applies to eligible hosted OpenAI and Anthropic native sessions, not
local inference, an agent loop running on the worker, custom servers or old
turns without identities. A missing grant, unsupported version or inconclusive
result must not trigger an automatic copy, a different computer or a retry.

## What authorizes a continuation

1. The relay's 45-second timer measures **computer availability**. A direct
   heartbeat can leave a `runtime: serverless` hint after expiry, not live
   context or control authority. Single-session metadata reports
   `pending_delivery` for queued or running computer messages and copies.
   Absence of this field is not clearance. A command acknowledgement is not
   a model reply. Transferring a known hosted chat requires `explicit_copy: true`.
2. The gateway advertises `native.continuity.v1`. An authenticated tenant grant
   and the original native ID scope `GET /v1/sessions/:id/continuity`. Viewing
   does not consume a handoff, take over a worker, start a guest or mark the
   original stream as lost. The mobile view has conditional display history.
   An unchanged cursor means retain the current history, not clear the tab.
3. `active` requires a matching running turn or evidence of another lease
   holder. `ready` requires a committed checkpoint matching the transcript tip
   and a supported execution mode. A pending handoff, failed or interrupted
   attempt, unknown outcome, unsupported mode or legacy checkpoint blocks
   continuation of that attempt. A read conflict never authorizes sending.
   A blocked mobile view can separately offer `after_turn_id` for a **new**
   message. Without that field, do not infer permission from a lost lease,
   elapsed time, a computer heartbeat or `native.after_turn.v1` in health.
4. With [the runtime inbox](SERVERLESS.md#send-before-history-or-a-previous-reply-is-ready-nativeinboxv1),
   `POST /v1/mobile/native-inbox` sends the message and its new turn UUID
   without a client-selected parent. The gateway saves the exact predecessor,
   checks relay delivery, account and provider, and admits only on the matching
   committed revision. Resolve a lost response by exact inbox receipt, not
   by a second POST. If the predecessor stops, dependent work cannot silently
   follow another turn.
5. The original exact-revision path checks the login, tab, draft, outstanding deliveries,
   offline relay, provider and current revision. `POST /v1/mobile/native-turn`
   accepts the session ID, committed revision, new content and optional
   `images` (up to four validated MIME/base64 pairs), with a fresh turn UUID
   in the headers. After a stopped turn, include the exact `after_turn_id`
   and omit the revision only when there was no prior commit. Neither ID
   acknowledges tool effects. The gateway checks again under the
   desktop's session lease. Acceptance is not completion. The phone never
   supplies history, policy, a worker binding or an execution result.
6. By default, the desktop view returns at most 32 committed pairs. On reopen,
   the desktop can send `X-Jcode-Desktop-Anchor` with its pending or last
   acknowledged turn UUID. The gateway retains the last desktop receipt and
   all subsequent phone receipts. For a longer gap it can return the exact
   anchor and every phone pair through the current revision, subject to the
   response size limit. This read hint never authorizes a submission.
   Older gateways ignore the hint. A missing anchor, including one discarded
   before the upgrade, still blocks automatic recovery. Never match by message
   text or replace the stored transcript to get past a revision check. The
   gateway retains tool history the desktop never saw.

The gateway also keeps the last 64 submitted turn UUIDs in each native or
direct Cloud chat checkpoint, including failed and interrupted attempts. It
rejects a repeated submission before dispatch, even if a newer turn succeeded.
These IDs are not replies or permission to resume. Only a verified one-use
handoff can continue an admitted turn across a planned rollout. Older gateways
may have retained only the last attempt. Never infer from the absence of a
record that a request is safe to replay.

## Reproduce the disconnect on Linux

Use matching native and mobile sources, the backend Worker test dependencies,
Docker, SSH and a locally built execution test image. Build the test executables
with `justrust test --locked --lib --no-run` for `-p jcode-app-core` here and
`-p jcode-mobile` in the mobile checkout. Set the variables below to the test
executable paths, backend checkout and image.

```sh
python3 -B scripts/serverless/test_continuity.py \
  --backend "$BACKEND" --image "$IMAGE" --binary "$APP_TEST" \
  --mobile "$PHONE_TEST" \
  --mobile-test app::synced_sessions::chat::native::tests::native_continuity_loopback
```

The default waits for natural heartbeat expiry. Use `--expired` for a quick
check only, or `--bundle DIR` to exercise a pinned Worker candidate. Omit
`--mobile-test` when supplying the mobile-core test binary instead. The harness
uses synthetic accounts and inference, a local Worker/D1 and AuthProxy, a
real gateway and agent, and a host-key-pinned guest on an internal network.
It disconnects the original stream and worker between calls, verifies explicit
sandbox recovery and continues the original chat with the mobile client. The
harness then submits 45 more identical phone prompts, each against the previous
committed revision. It verifies the legacy 32-pair view and checks that two
desktop opens restore all 46 phone replies exactly once, by ID. It also checks
stale submission rejection and removes a dispatched write's receipt. The last
case must stop without a replay. This is not a physical phone test.
