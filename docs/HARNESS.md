# Harness details

## Turn outcome and stdio cleanup

A bridge advertising `turn_outcome` includes `success` in `turn_done`. Natural
completion emits `true`. An abnormal stop emits `false` and `stop_reason` (the
same enum as `turn_stopped.reason`). Older bridges can omit both fields: use
their earlier `turn_stopped` and `error` events rather than assuming success.
Losing the transport is not a successful completion.

For jobs that own a temporary session, launch `jcode api-bridge --stdio
--cleanup-on-eof`, create a session on the fresh connection, and wait for
`attached` before submitting work. Closing stdin then requests cancellation
if work is pending and archives the session. Archiving is reversible, not
deletion. Plain `--stdio` does not request this cleanup. Explicit attachment,
detach, fork, transfer, or a switch of session relinquishes cleanup ownership.
This option does not reclaim an already lost daemon connection or kill a daemon.

## Session subprocess environment

Clients can replace the current session's subprocess environment overrides using
`SetSessionEnv` (or the SDK's `setSessionEnv` / `set_session_env` helper). The map
replaces, rather than merges with, previous overrides. An empty map clears it.
Keys must be nonempty and contain neither `=` nor NUL, values cannot contain NUL,
and `JCODE_*` keys are reserved (case-insensitively).

These overrides apply to session-owned Bash subprocess launches, including queued
background launches. Each accepted job keeps its own snapshot. Updating or
clearing a session's map does not alter already accepted jobs or running
processes. Overrides do not mutate the daemon's process environment. They are
not a general override of provider authentication/configuration, shared MCP
servers, or unrelated daemon services.

Forks, transfers, and swarm children receive independent copies of their parent's
current overrides. Subsequent parent updates do not update existing children.
Clearing conversation history carries overrides to the replacement session ID.
Attaching an existing session uses that target's overrides, never the temporary
connecting session's map.
Session teardown removes the live registry entry, not environment copies already
held by running jobs. Independent sessions do not receive another session's map.

**Overrides are ephemeral and are explicitly lost on daemon restart or reload.**
They are not saved in session JSON, journals, reload recovery, or conversation
history. Loading a saved session does not restore them. Clients must reapply
overrides before submitting resumed work, including after reconnecting to a
restarted daemon. Automatic recovery may run without them: this feature adds no
fail-closed recovery barrier and must not be treated as one.

This is environment isolation, not a security sandbox or secret-redaction system.
The registry does not intentionally log or persist values, but a command can print
its environment into tool output, write it to disk, or transmit it elsewhere.
Subprocesses inherit ordinary daemon environment variables unless overridden,
and OS process inspection or another program running as the same user may expose
secrets. Only supply credentials to trusted commands and trusted child agents.

## Session tool HTTP proxies

`SetSessionEnv` also controls proxy routing for session-owned `webfetch` and all
local `websearch` engines: DuckDuckGo, Bing (HTML and API), SearXNG, custom HTTP
backends, and Kagi. This does not change API-key or endpoint resolution, which
still uses the existing tool configuration and daemon environment.

Recognized keys are `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, and `NO_PROXY`, plus
their lowercase aliases. Each exact key resolves from the session first, then
the daemon environment. Reqwest's uppercase-first alias precedence is applied
after that layering. Consequently a lowercase session alias does not override an
inherited uppercase alias. Scheme-specific proxies take precedence over
`ALL_PROXY`. Empty scheme-specific values fall back to `ALL_PROXY`, while an
empty uppercase alias still masks its lowercase alias. `NO_PROXY` retains
reqwest's host/domain/IP/CIDR/wildcard matching. Setting only `NO_PROXY` preserves
the inherited proxies for other hosts. As in the current reqwest system matcher,
CGI mode (`REQUEST_METHOD` present) disables proxy routing.

No proxy keys, or clearing the session map, restores the original daemon-client
behavior. Otherwise each tool invocation selects immutable effective proxy
settings before making requests. Updates affect only new invocations, not an
in-flight response, redirects, or a search invocation's fallback engines. The
existing user agents, connection/pool settings, fetch timeout overrides, and
custom/Kagi redirect and timeout policies are preserved. Invalid proxy settings
fail closed with a redacted error, never silently retry via daemon credentials.
Reqwest's existing redirect authentication behavior is unchanged: a cross-host
plain-HTTP redirect strips `Proxy-Authorization`, although it keeps the selected
proxy route. HTTPS CONNECT authentication and same-host redirects retain the
selected proxy credentials. Proxies requiring authentication on every redirected
plain-HTTP hop may reject that cross-host hop.

Clients share connection pools by effective proxy configuration and HTTP policy,
not session ID. The process-wide LRU holds at most 32 configurations/policies.
Replacement, inheritance, clearing, and session teardown remove cached clients
whose effective configuration is no longer referenced by any live session.
In-flight client clones survive eviction and cleanup. Proxy cache debug output
and transport errors do not expose proxy credentials or retain unsafe error
source chains. The ephemeral environment registry is still not a sandbox.

Provider/model requests (including provider-native web search) and daemon-internal
updates, telemetry, usage, authentication refresh, and catalogs remain on daemon
configuration. OpenAI's raw WebSocket transport is unchanged and does not gain
HTTP proxy support here. Remote HTTP/SSE MCP clients also remain daemon-scoped.
Stdio MCP servers are shared/pool-scoped processes inheriting daemon environment,
not per-session overrides. Do not use session credentials to configure shared MCP
servers without a separate per-session transport/process isolation design.

## Session context ceilings

The harness API supports a persistent compaction ceiling for each session:

```json
{"v":1,"id":42,"req":"set_context_cap","session_id":"session-id","max_context_tokens":600000}
```

The reply reports both the normalized override and the effective budget:

```json
{"v":1,"reply_to":42,"ev":"context_cap_changed","session_id":"session-id","max_context_tokens":600000,"effective_budget":600000}
```

The effective budget is the smaller of the model's context window and the session
ceiling. If no session ceiling is set, `[compaction] max_context_tokens` supplies
the ceiling instead. A global value of `0` means the model window is uncapped.
A session override replaces the global ceiling, so it can raise or lower it, but
can never exceed the model window.

Pass `0` or `null` to clear an override and return to the current global default.
Overrides are isolated between sessions, saved with the session, and restored on
resume after a daemon restart. Older sessions without this field inherit the
global default. Model changes recalculate the budget without discarding the
override.

Changes requested during a running turn wait for the session lock without blocking
the connection's request reader. Lowering the ceiling does not interrupt the
active request or immediately rewrite the transcript. Existing compaction
thresholds apply to subsequent requests. Use `compact` to request compaction
explicitly. The ceiling is a compaction budget, not an exact outbound token limit.

Rust SDK: `client.set_context_cap(session_id, Some(600_000))`.
TypeScript SDK: `await client.setContextCap(sessionId, 600_000)`.
Both return the effective budget. Live `token_usage` events also carry an optional
`effective_budget` from the daemon, allowing clients to render a context meter
without treating the model's full window as the active compaction budget.

### Reading bridge usage events

`token_usage` is a snapshot of the latest **provider request**, not a delta or a
running turn total. One turn can make several requests as it uses tools. Replace
live counters rather than summing events: providers may revise their counts while
streaming. Older daemons may also repeat the last snapshot at completion.

A remote agent may report only its final provider response. Its `token_usage`
can include a valid price for **that response**. It does not cover earlier
requests in the remote loop, so history omits the turn's token and cost totals.

Cache counters are provider-specific. OpenAI includes cache reads in `input`,
while Anthropic reports reads and writes separately. `cache_write_ttls`, when
present, splits `cache_creation_input` into `five_minutes` and `one_hour` token
counts. Do not add those counts to the write total. Missing counters are unknown,
not zero. If write prices differ by TTL, an aggregate alone is not enough to
price those writes.

From bridge v1.17, `prompt_tokens` is the full prompt for this request,
including reads and writes exactly once. Prefer it to inferring the transport
from a model name. Optional `pricing` describes the same snapshot:

- `{"status":"metered","nanos":"0"}` is an explicit zero estimate. Nanos are
  billionths of one US dollar, encoded as a decimal string on the **public
  bridge** and in TypeScript, and exposed as a `u64` in Rust.
- `{"status":"unpriced"}` means the provider reported no usable price.
- `{"status":"partial"}` means the snapshot is incomplete or ambiguous.
  Required numeric fields can contain zero placeholders. Do not price them.

An absent price is not zero. This is an API-equivalent estimate, not a
subscription bill, provider-reported USD, or an instruction to update a ledger.
The final receipt can arrive after the text ends. Both SDKs replace the latest
request's usage, including a terminal partial snapshot. In history,
`response_stats.prompt_tokens` and `response_stats.metered_cost_nanos` are
independent turn **totals**. Each requires complete, non-overflowing coverage
of its metric across all recorded assistant rounds.

By default v1 uses numeric `input` and `output` on `token_usage`, whereas
`tool_done.output` is text. Dispatch on `ev` before decoding event-specific
fields. Raw JSON clients that need distinct field names can send
`"named_token_usage":true` in `hello`. If `hello_ok.capabilities` includes
`named_token_usage`, usage frames use `input_tokens` and `output_tokens`
**instead of** `input` and `output`. Tool events remain unchanged. With an
older bridge, fall back to decoding by `ev`.

## Token optimization

`agentgrep` is jcode's grep tool, built for agents. Matches include file structure, such as functions and their locations, so an agent can understand the surrounding code without reading an entire file. Results are adaptively trimmed based on what the agent has already seen to reduce repeated context.

See the [agentgrep implementation](../crates/jcode-app-core/src/tool/agentgrep.rs).

## KV cache

Provider-side prompt caching lets repeated prompt prefixes reuse work from earlier requests. Jcode monitors provider-reported cache usage and compares request signatures to detect meaningful cache misses. The monitor runs inside the agent, so clients receive the same classified cache-miss events.

Cache reuse depends on the provider and the request. Monitoring makes misses visible rather than guaranteeing that every request will hit the cache.

See the [KV cache monitor](../crates/jcode-base/src/kv_cache_monitor.rs).

## Todo planning hierarchy

Define plans as **phases → lanes → items**, including plans with only one phase or lane:

```json
{
  "phases": [
    {
      "phase": 1,
      "lanes": [
        {
          "lane": "implementation",
          "items": [
            {
              "name": "Implement the change",
              "description": "Implement and validate the requested behavior",
              "status": "in_progress",
              "priority": "high",
              "confidence": "validated"
            }
          ]
        }
      ]
    }
  ]
}
```

Phases execute in declared order. Lanes within a phase can run in parallel, while items within a lane run in order. Items inherit phase and lane membership from their enclosing containers. Update existing items by `name` rather than resending the hierarchy. Names must be nonblank and globally unique across all phases and lanes. Use `description` for longer context and `rename_to` for an explicit rename, for example `{"update":[{"name":"Implement the change","rename_to":"Implement the feature"}]}`. Internal IDs are generated automatically and preserved when replacing a plan with the same task names. Legacy `id`/`content`/`details` calls remain accepted for compatibility. Flat saved todo lists remain compatible internally with storage, swarm coordination, and rendering.

A lane can optionally replace the default whole-prior-phase barrier with specific
prerequisite task names from strictly earlier phases. For example, add this phase
after the phase above:

```json
{"phase": 2, "lanes": [{"lane": "tests", "after": ["Implement the change"], "items": [
  {"name": "Test the change", "status": "pending", "priority": "high"}
]}]}
```

The tests lane can start as soon as `Implement the change` is successfully completed, even
if an unrelated lane in phase 1 is still running. Omit `after` to retain the
phase barrier. When present, `after` must contain unique, existing task names and
must not be empty. `remove`, `add.after`, and `update.lane_after` also reference
task names. Ambiguous names in legacy saved lists are rejected rather than
selecting an arbitrary task. Saved items
carry this setting as `lane_after`. Cancelled or deleted prerequisites do not
satisfy the dependency. The TUI shows concise `tests: after 1/1 · met`
progress and does not dim a prerequisite-ready lane merely because its phase is
later. This note describes the prerequisite gate, not the lane's lifecycle or
other blockers.

## Reviewing future directions

When a write completes the last open todo, include `future_work` in **that same call**. This also applies to creating an already finished list. Compare the result to the original user request, not just the last subtask. Use `[]` when there is nothing left to suggest. Do not invent work. A missing review rejects the write before any item is marked complete.

```json
{
  "update": [{"name": "Implement the change", "status": "completed"}],
  "future_work": [
    {"name": "Verify readback on the requested target", "relevance": "necessary"},
    {"name": "Check the target logs for readback errors", "relevance": "related"},
    {"name": "Compare other platforms", "relevance": "optional"}
  ]
}
```

The completed transcript shows **Future directions** below the lane rows. The default theme uses a plain cyan heading, blue item text and relevance labels colored by urgency:

| Relevance | Default color | Follow-through |
| --- | --- | --- |
| `requested` | Red | The user explicitly asked for it. Jcode automatically adds a pending todo in a new phase. |
| `necessary` | Orange | The work is essential to deliver the request. Jcode automatically adds it as a pending todo. |
| `related` | Yellow | Authorized work that directly advances the request. Jcode automatically adds it as a pending todo. |
| `optional` | Green | A nice-to-have stays a note, even after the other directions are completed. |

Jcode adds all three actionable kinds to the same next phase during the completion write. Do not send a separate `add` call. In the example, both readback checks are already pending when the tool returns. The platform comparison stays a note. Changing auto-poke settings affects whether an unfinished checklist triggers another turn, not whether the todos are created.

Complete and verify the new todos. Split independent work between the coordinator and swarm workers in lanes of comparable effort, not necessarily equal item counts. Keep dependent steps in order.

Each direction's dot shows status separately: `●` for work added to the checklist, `○` for optional notes and `◌` for unqueued work, such as a direction held by an impossible goal or the five-round automatic expansion limit. Repeated names do not reopen completed work. Later reviews preserve the directions for this plan, including when the final review is empty. Clearing the plan or replacing all its tasks resets the history.

## Cancelling a todo

The active plan uses three statuses: `pending`, `in_progress`, and `completed`.
Cancel work you no longer intend to do with an action rather than another status:

```json
{"cancel":[{"name":"compiler-promotion","reason":"Superseded by publish-built-014"}]}
```

Cancellation removes the item from the plan and records why it was withdrawn.
It does not count as successful completion. If another lane explicitly depends
on that item, redirect its prerequisite to a replacement or explicitly clear
that dependency before cancelling (or in the same edit).

Cancellation history records the original item, reason, and timestamp under `JCODE_HOME/todos/cancellations/`. Local sessions use `<session-id>.json`. Hosted sessions use `tenants/<tenant>/<session-id>.json`, and gateway swarm workers use `workers/<worker-id>.json`. Sessions with the same name in different tenants have separate histories.

When space is tight, the collapsed pinned todo view prioritizes rows with live workers before showing `+N more`. This is a display choice only. Expanding the list restores plan order, and scheduling and dependencies are unchanged.

## Pausing a todo

A todo has no "blocked" state. If the agent replies to two consecutive automatic reminders without calling a tool, Jcode stops sending reminders for that request. The original reply does not count. A tool call resets the count, even if it fails. The todo stays open, and a new message or `/poke` resumes work. Reminders do not grant permission to take actions that require approval.

These conditions pause individual todos or goals independently of that [auto-poke limit](TODO_FOLLOWUP_CONFIGURATION.md#daemon-ownership):

| Field | Level | Pauses until | Use for |
| --- | --- | --- | --- |
| `waiting_on: {ids, reason}` | todo | the listed background tasks or `await_members` waits finish | work that is already running somewhere else |
| `requires_user_auth: {reason}` | todo | the user authenticates and the field is cleared with `null` | a login, 2FA prompt, or credential the agent has no access to |
| `cannot_complete: "<reason>"` | goal | the reason is cleared with `""` | a goal that is genuinely impossible |

```json
{
  "update": [
    {"name": "Compare benchmark", "waiting_on": {"ids": ["bench-task"], "reason": "Rerun in progress"}},
    {"name": "Deploy to production", "requires_user_auth": {"reason": "Log in to the deploy dashboard"}}
  ],
  "goals": [
    {"group": "migration", "delivery_state": "undelivered", "verification_state": "unchecked", "cannot_complete": "Source data was deleted upstream", "closed_feedback_loop": "absent", "feedback_loop": "None possible", "feedback_loop_relevance": "indirect", "feedback_loop_coverage": "narrow", "feedback_loop_traceability": "unmapped"}
  ]
}
```

These are conditions on unfinished work, not lifecycle statuses: keep the todo pending or in progress. A failed command, a retry, an approval, or a decision is not a reason to pause: `requires_user_auth` is only for authentication the agent cannot perform itself. `waiting_on` also accepts a bare list of IDs. Both todo pauses clear automatically when the todo is completed or cancelled.

The TUI shows the waiting reason on the todo row, marks a required login with **✋ Needs your login**, and lists a goal that cannot complete in the footer above the composer. Independent work stays actionable in every case.

The former `external_blocker` and `completely_blocked` item fields were removed. Saved todos that still carry them load as ordinary actionable todos, and a tool call that sends them is rejected with a pointer to the fields above.

### Resume when a user or device takes an observable step

Use `waiting_on` when the workspace can detect the result of an action. Start a bounded, read-only background verifier **before** asking the user to act. Have it check the current state as well as listen for changes, and finish on fresh evidence or fail on timeout. For example, a pairing verifier can watch for a new pairing record, a connected device and three recent sensor readings. A click or an old pairing record alone is not proof of a working feed.

Attach the returned background task ID to every todo that depends on that signal. For independently observable events, use separate verifiers and IDs. For example, after starting two verifiers with `bash` and `run_in_background: true`:

```json
{
  "intent": "Resume as each device check finishes",
  "update": [
    {"name": "Confirm pairing", "waiting_on": {"ids": ["pair-task"], "reason": "Waiting for the base to acknowledge pairing"}},
    {"name": "Verify live feed", "waiting_on": {"ids": ["feed-task"], "reason": "Waiting for fresh readings"}}
  ]
}
```

Finish independent work, then tell the user what to do. Do not ask them to type “done” when a verifier can observe the result. A receipt, including a failed exit, wakes the agent to inspect the evidence with `bg`. It does **not** check off a todo or grant permission. On success mark the relevant todo complete. Clear a wait with `waiting_on: null` when no longer needed. `requires_user_auth` is for authentication the agent cannot complete and suppresses automatic wake for that item. Text alone is not an event listener.

The daemon can wake an idle session. The [hosted coordinator](SERVERLESS.md#hosted-todo-listeners) instead parks the same authorized request for up to one hour after its first waiting reply. No separate scheduled model turn is needed.

## Live worker status in todo lanes

An assigned worker's todo lane shares the opened session's live status renderer: activity spinner, observed input/output tokens, streaming throughput, connection, elapsed time, and current tool intent. Missing telemetry is not guessed from context size or lifetime totals. Waiting and stopped workers show their available reason instead of a live spinner. A todo that needs the user to log in pauses only itself, without hiding independent work in the same lane.

Passive worker status is displayed with the todo lanes rather than in a second list beside the pinned todo band. Focused worker navigation and transcript controls remain available.

## Hill-climbable measurements

A hill-climbable task has a concrete objective and a repeatable way to measure progress. Instead of stopping at an assertion that the work is done, an agent can make a change, measure the result, and iterate against that feedback.

Jcode's todo assessments record the feedback loop, its coverage, how directly it tests the requested outcome, and the evidence for stopping. This distinguishes an implementation change from a validated user workflow.

See the [todo tool implementation](../crates/jcode-app-core/src/tool/todo.rs).

Portable downstream decoder fixtures for both wire formats are in [fixtures/bridge-v1](fixtures/bridge-v1/README.md).

## Inline HTML previews (mobile and desktop)

On mobile, send `"supports_inline_html":true` in the initial `hello` alongside
`"client":"jcode-ios/2"` (or your own client name). Repeat on reconnect.
Rust clients set `ConnectOptions.supports_inline_html` or
`SshConnectOptions.supports_inline_html`. Omitted means off, even if the
client name contains `inline_html_v1`. Only opt in with a sandboxed renderer.

The bridge adds the private slash-delimited `inline_html_v1` marker to daemon
`client_name`. The eager `inline_html` tool is available for the issuing
connection's turn, not for other clients attached to the session. No separate
capability frame or tool callback is needed.

Match the top-level tool call to its successful result by call ID. Render the
persisted input, e.g. `{"title":"Plot","html":"<canvas></canvas>"}`, on both
live completion and history replay. Both fields are required nonblank strings.
`html` is limited to 262144 UTF-8 bytes. The output is just `Interactive preview
ready.` Never render partial, failed or unmatched calls. Unsupported clients
can show a normal tool row.

Treat HTML as untrusted even on replay. Display the title as plain text. Run
the document in an isolated sandbox with no ambient file, credential or native
access. `inline_html_v1` only promises a renderer. A client can stay fully
offline. Neither the tool input nor the receipt selects the network policy.

Live previews on supporting mobile clients can load HTTPS resources, use
fetch and open secure WebSockets automatically, including on history replay.
The sandbox has an opaque origin and normal CORS restrictions. Passive
snapshots stay offline. `window.jcode?.web` reports support, not connectivity.
Keep core content usable offline. Never embed secrets in HTML or send private
data to external services without the user's instruction.

Tapped HTTP(S) links and `window.open(url)` go to the system, not a new page
inside the sandbox. `<input type="file">` lets the user choose a file. If
`window.jcode` is present, directly handle a user click with **one** of
`openURL(url)`, `copyToClipboard(text)`, `share(text)` or `sendPrompt(text)`.
Each takes one nonblank string of at most 4,096 UTF-8 bytes and returns a
promise indicating acceptance. `sendPrompt` creates a separate editable draft,
never a sent turn. These actions are not agent tools.
