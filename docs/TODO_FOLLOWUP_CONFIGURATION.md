# Todo follow-up configuration

The aggregate turn-end weak-point reminder is **disabled by default**, including for existing configurations that omit the setting. The display-only **Todo completion** report does not depend on this toggle or on auto-poke.

To opt in, add the following to `~/.jcode/config.toml` (or your `JCODE_HOME/config.toml`):

```toml
[features]
todo_gate_digest = true
```

Set `todo_gate_digest = false` to disable automatic quality reviews again. Auto-poke must also be enabled for a model follow-up to run (`features.auto_poke`, or `/poke on`). `/poke off` does not hide completion reports. Incomplete-work and delivery pokes are independent of the quality-review toggle.

Checking off the last task does not deliver the goal. If auto-poke is on, a goal explicitly assessed as `undelivered` or `partially_delivered` can prompt a concrete next action within the user's request. This also applies to a goal with no tasks yet. A missing legacy assessment does not trigger a delivery poke. A goal with only cancelled tasks, a `cannot_complete` reason, or a documented stop is exempt. Auto-poke does not repeat the same unchanged delivery gap or treat it as success.

## Delivery and verification

Each submitted goal must report `delivery_state`. Assess the **user’s requested outcome**, not the amount of work performed:

| Delivery | Meaning | TUI indicator |
| --- | --- | --- |
| `undelivered` | No requested deliverable has been supplied yet. Supporting work may be complete. | Red, with a text label |
| `partially_delivered` | The user has received a usable, separable part of what they requested. | Amber, with a text label |
| `delivered` | The user has received the requested outcome. | Green, with a text label |

`verification_state` separately records how the work was checked: `unchecked`, `checked_in_isolation`, or `checked_end_to_end`. Passing tests does not promote delivery. For example, if the request was a proof, checking a supporting lemma is `undelivered` with `checked_in_isolation`, not a partial delivery of the proof. Conversely, an artifact can be delivered without having been checked end to end. Task-only updates need not resubmit goals.

Legacy `not_started`, `change_made`, `integrated`, and `workflow_validated` are not evidence of delivery. Only `outcome_delivered` maps to `delivered`. A missing historical assessment is not the same as an explicit `undelivered` assessment.

## Daemon ownership

For daemon-backed sessions, the daemon owns the follow-up policy for every client, including local TUI, SSH/cloud, mobile and SDK connections. Clients display progress and send `/poke` controls, not their own continuation messages. A stopped model response is an internal turn boundary, not yet a completed harness request. The daemon checks continuation before publishing `Done`, ready status or a finished mobile push. Continuation runs under the same execution lease and terminal identity as the original request.

The host's configuration supplies the initial default. Per-session `/poke on` and `/poke off` controls are persisted, and attaching another client does not override them. `/poke off` can be sent while the agent is busy and stops subsequent continuation, without cancelling the current model response. Explicit cancellation still stops the current request.

If the provider returns `invalid_request (cyber_policy)` with auto-poke on, the daemon sends one visible `[auto]` reminder to keep going only with permitted work, even without an open todo. It keeps the current model and conversation instead of resending the original prompt. The original request and its todo pokes share that one attempt. A second rejection ends the request and shows the provider error.

Other policy errors, interrupted turns, and non-replayable failures do not trigger this reminder. The daemon also skips it for native agents that can only receive the last visible user prompt.

Standalone `jcode run` creates an in-process Agent rather than submitting its turns to the daemon. It retains its local continuation loop. A daemon started for its swarm tools does not own that Agent.

Auto-poke stops for the current request after **two consecutive automatic follow-ups without a tool call**. The original reply does not count. A tool call anywhere in a follow-up resets the count, even if the tool reports an error or the todo list stays unchanged. The todos stay open. Send a new message or use `/poke` to resume, or `/poke off` to disable automatic follow-ups. The same limit applies to standalone `jcode run`, which reports `auto_poke_stopped` with reason `no_tool_calls` in NDJSON mode.

The reminder asks the agent to continue work already authorized without waiting for another reply. It does not grant new permission. If nothing else can proceed without approval, the agent should ask once and stop.

Four conditions exempt unfinished work from automatic continuation: a todo `waiting_on` background tasks that are still running, a todo assigned to a worker with an active turn, a todo marked `requires_user_auth` (**✋ Needs your login**) until the user completes a login or other authentication the agent has no access to, and every todo of a goal whose `cannot_complete` reason is set. None of them marks work completed, and independent actionable todos still continue normally. There is no item-level "blocked" state and no timed blocker review. See "Pausing a todo" in `docs/HARNESS.md`.

When enabled, recorded todo gate observations produce the existing aggregate reminder once per completion cycle, after open work finishes and before the completion gates. Repeated observations during that cycle do not trigger another aggregate reminder. New open work starts another cycle. The TUI and headless `jcode run` both respect this setting.

Standalone embeddings that own an Agent without a daemon may use the pure shared policy and should apply their configuration explicitly. Daemon clients must not run a second copy of this loop:

```rust
let mut policy = jcode_sdk::todo::FollowUpPolicy::new(config.features.auto_poke);
policy.set_gate_digest_enabled(config.features.todo_gate_digest);
```

The shared policy also defaults to no digest. `reset_cycle()`, `enable()`, and `disable()` preserve its explicitly configured digest toggle. Apply the returned observation-clearing effects through the client's normal acknowledgment path.

The final-response handoff asks the agent to clean up its own disposable task artifacts before replying. The default system prompt also directs cleanup after deployment and validation, including turns that need no final-response follow-up. Cleanup preserves user/session data, active resources, other agents' work and `KEEP`-marked evidence; retained evidence gets a `KEEP` note with its reason and retention date. These are model instructions, not an automatic disk sweep.
