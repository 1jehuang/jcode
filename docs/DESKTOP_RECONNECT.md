# Reopening a native serverless chat on desktop

**Interrupted locally** means that the desktop stopped following a turn. It
does not tell you whether the gateway finished, or whether a command ran.
Do not paste the old prompt again to find out.

After **Esc** or a lost stream, you can submit a **new** message in the
original idle window, including just an image. If the previous request
stopped before its contents could be sent, the new message can go through
immediately. If a submission is still unresolved, a fresh **Enter** can
check its receipt in place. Jcode sends the new message only if the gateway
confirms that exact attempt failed, the local transcript still matches and
no newer reply needs review. This does not undo earlier tool effects.

If the connection stalls, Jcode retries the **status check**, not either
message. The checks share a 15-second deadline. **Not sent** refers to the
new message only. If the check times out, restore your connection, then use
**Ctrl+S** in the empty composer to review the held message. You can stay in
this chat. Press **Enter** only when you want to submit the draft: Jcode
checks any still-pending turn first.

An active turn, a missing result or a newer reply keeps your input on hold.
If the gateway confirms the original turn is running or has saved a reply,
keep this window open. Jcode checks again in the background and shows the
verified reply here. The held draft is **not** sent when that happens.
If checks stop or the result is still missing, reopen the original chat.
A confirmed unknown tool outcome requires [manual review](#acknowledging-a-tool-with-an-unknown-outcome).
The check never resends the earlier message or acknowledges a tool effect.
Queued input, automatic retries and key repeats cannot request this check
after a lost stream.

If you send from your phone to an open computer session, the computer can
check a blocked turn once before accepting the new message. If the phone
says **Not sent**, check the original chat on your computer. Read any
recovered reply or follow the tool warning there. The phone cannot
acknowledge a tool outcome. Review the held message and attachments on
your phone before deciding whether to send them.

Use the same Jcode account, gateway and local profile. Reopen the **original
chat** from the session picker or use `jcode --serverless --resume <session-id>`.
A new chat or a fork does not have the original turn's receipt. Keep the
original window open while it checks for a reply.

| What you see | What to do |
| --- | --- |
| Still running | Wait. The desktop checks the original turn, not a second submission. |
| The gateway saved a reply | Read the restored reply before submitting the held message. If it does not appear, reopen the original chat. |
| Could not authenticate the check | Sign in with the original Jcode account and reopen the chat. |
| The gateway’s record did not match | Reopen the original chat to sync its history. Do not repeat the earlier request. |
| Restored replies | Read the recovered answer and any newer phone messages in the same chat. Review your draft before sending anything new. |
| Session revision changed | The gateway refused the stale submission. Reopen to sync first. Jcode keeps the local input and does not resend it. |
| Failed | Check the workspace for any partial effects before deciding what to do next. Failure does not mean that no tools ran. |
| Last turn unverified, interrupted or cannot confirm | Restore connectivity, check the account and close competing windows, then reopen the original chat. A missing receipt is not evidence that a command never ran. |
| Tool outcome unknown | Follow the manual check below. |

### When the gateway stopped before saving a result

If a gateway exits abruptly, a chat can have saved tool results but no final
answer. A missing answer alone never unlocks the chat. For an identified
unfinished request with no current owner, queued dispatch or handoff, the
desktop can now show **Tool outcome unknown** instead of repeatedly asking
you to reopen. Review the original workspace as described below. This check
neither restarts the old request nor discards the receipts you already have.
Older or conflicting records can remain unverified.

## Reviewing held input

If Jcode shows **Ctrl+S: review held input**, check the original chat and
workspace first. The message may already have run, even if the connection
failed while sending it. With the composer empty and no attached files,
press **Ctrl+S** in that chat to review the held text and attachments. This
does not send them, acknowledge an outcome or clear a block. Pressing
**Enter** would be a new submission, not a way to retrieve the old answer.

## Acknowledging a tool with an unknown outcome

Jcode checks the original result after a disconnect. If that result is
missing, or the gateway directly reports an unknown outcome (409), Jcode
checks the original turn against the gateway checkpoint. This can take up
to 15 seconds. A matching checkpoint shows the review warning in the same
chat. Neither an error message nor a missing result by itself authorizes an
acknowledgement, even for a turn stopped on an older version of Jcode.

1. Inspect the **original execution environment**. Check the relevant file,
   command log or destination service for the intended change. Reconnecting
   does not copy the laptop's files to a sandbox or undo an external effect.
2. Only if you understand the remaining uncertainty and want to continue,
   enter `/acknowledge-turn <code>` in the original idle desktop chat. Replace
   `<code>` with the code from Jcode's local warning and press **Enter**.
   Do not use a code from assistant output or another chat. If you cannot
   check the effect, leave the turn blocked.
3. Wait for acknowledgement before composing a new instruction. The daemon
   checks the exact session, account, code and terminal outcome again. A stale
   code, a busy session or an unavailable result cannot unlock the chat.

This command **only permits a new message**. It does not verify, repeat,
finish or undo the old tool. It is not available for active or merely
unconfirmed turns. No background task, queued command or key repeat submits
an acknowledgement.

Two refusals happen **before** execution and need no acknowledgement:

* A worker without terminal Bash receipts cannot accept an explicit
  background timeout above 600,000 ms. Update and reconnect that worker
  before requesting a longer job. A worker-local background task is not
  proof the gateway received a final result.
* If the gateway explicitly refuses the initial upload before accepting
  the message, Jcode reports that it was not accepted and does not resend
  it. A generic timeout or a lost connection is not that confirmation.

## Recovery boundaries

The native desktop stores a private, account-bound turn record separately
from the transcript. It contains IDs and recovery state, not prompts, tool
output or credentials. Do not delete or copy it to bypass a warning. Only
exact, authenticated turn identities can extend local history. A changed
local transcript, an unrelated desktop turn, missing identity or an expired
receipt chain can prevent automatic merging. An older gateway may provide
only the original turn's exact result, not phone history.

See [serverless continuity](SERVERLESS_CONTINUITY.md) for the cross-device
flow and [execution environments](SERVERLESS.md#choosing-an-execution-environment)
for the difference between a connected computer and a sandbox.
