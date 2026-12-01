# jcode ACP extension (`_jcode/*`)

Status: version 1. Implemented in `src/cli/acp/jcode_ext.rs`.

Standard ACP has no way to steer a running turn, show subagents, track
background tasks or report account usage. `jcode acp` adds these as vendor
extensions, the same way Grok uses `_x.ai/*` and Kiro uses `_kiro/*`. Clients
that do not opt in see nothing new.

The extension has four parts:

| Extension          | Client → agent request | Agent → client notification |
|--------------------|------------------------|-----------------------------|
| `steer`            | `_jcode/steer`         | `_jcode/steer_update`       |
| `subagents`        | none                   | `_jcode/subagent`           |
| `background_tasks` | none                   | `_jcode/background_task`    |
| `usage`            | `_jcode/account_usage` | `_jcode/account_usage`      |

A usage or rate-limit failure of a prompt also carries structured `data` on its
JSON-RPC error (see "Rate-limit errors"). That needs no opt-in.

## Negotiation

### Agent announcement

`initialize` always returns the extension list under
`agentCapabilities._meta.jcode`:

```json
{
  "protocolVersion": 1,
  "agentInfo": { "name": "jcode", "title": "Jcode", "version": "0.x.y" },
  "agentCapabilities": {
    "loadSession": true,
    "_meta": {
      "jcode": {
        "profile": "standard",
        "extensionVersion": 1,
        "extensions": ["steer", "subagents", "background_tasks", "usage"]
      }
    }
  }
}
```

With `acp.profile = "extended"` or `"full"` the list also contains
`raw_server_event`, the older debugging stream of raw daemon events.

### Client opt-in

The client lists the extensions it handles in `initialize`:

```json
{
  "jsonrpc": "2.0", "id": 0, "method": "initialize",
  "params": {
    "protocolVersion": 1,
    "clientCapabilities": {
      "_meta": { "jcode": { "extensions": ["steer", "subagents", "background_tasks", "usage"] } }
    }
  }
}
```

jcode sends a `_jcode/*` notification only when its extension is in that list.
The requests (`_jcode/steer`, `_jcode/account_usage`) work without opt-in,
because sending one is already an opt-in. Unknown names are ignored. Only the
first `initialize` of a process counts.

In T3: identify jcode by `initializeResult.agentInfo.name === "jcode"` in
`packages/provider-acp-registry/src/server/adapter.ts`. Send the list through
the flavor's `clientCapabilitiesMeta`. Check
`agentCapabilities._meta.jcode.extensions` before enabling each feature, so an
older jcode keeps the plain ACP behaviour.

## Common fields

- `sessionId`: the ACP session the notification belongs to. This is always the
  parent session the client created or loaded.
- Times are RFC 3339 UTC strings.
- Fields shown as optional may be missing or `null`.

## 1. Steering (`steer`)

Steering adds a user message to a turn that is already running. jcode queues it
and the model sees it at the next safe point:

- after the current model response, or
- after a tool finishes, or
- after all tools of a step finish.

The running tool is not interrupted.

### `_jcode/steer` (request, client → agent)

Params:

| Field       | Type             | Notes |
|-------------|------------------|-------|
| `sessionId` | string           | Required. |
| `prompt`    | `ContentBlock[]` | Required. Same blocks as `session/prompt`: text, images, resource links and embedded resources. |
| `clientId`  | string           | Optional. Echoed in `_jcode/steer_update`. jcode makes one when missing. |
| `urgent`    | boolean          | Optional, default false. When true, jcode may skip the remaining tools of the current step to deliver it sooner. |

Result:

```json
{ "queued": true, "clientId": "steer-abc" }
```

Errors:

| Code     | When | `error.data` |
|----------|------|--------------|
| `-32602` | Missing `sessionId` or `prompt`, or an unknown session. | none |
| `-32000` | No `session/prompt` is running on this session, or it is being cancelled. | `{"jcode":{"kind":"no_active_turn"}}` |

On `no_active_turn` the client should send the message as a normal
`session/prompt`.

### `_jcode/steer_update` (notification, agent → client)

```json
{
  "sessionId": "session_x",
  "clientId": "steer-abc",
  "status": "injected",
  "point": "C",
  "content": "use the smaller fixture instead"
}
```

| `status`        | Meaning |
|-----------------|---------|
| `injected`      | The model now sees the message. `point` says where: `A` after the response stream, `B` the response had no tools, `C` between tools, `D` after all tools, `turn_start` it started a turn. |
| `followup_turn` | The turn ended before a safe point. jcode ran the message as a follow-up turn inside the same `session/prompt`. The prompt's response comes after that turn ends. |
| `cancelled`     | `session/cancel`, or a failed turn, ended the prompt before delivery. The model never saw it. |

Every accepted steer gets exactly one `_jcode/steer_update`, and it is sent
before the `session/prompt` response.

The `session/prompt` that was running does not resolve until all its steers
are delivered. Follow-up turns stream into it as usual.

### How T3 should use it

- Implement the flavor's `steering.send` with `_jcode/steer`. Return `clientId`
  as the steer id.
- Treat `injected` and `followup_turn` as the injection (`injectedSteerId`), and
  emit `steer.updated` with status `completed`. Map `cancelled` to `cancelled`,
  and put the text back in the composer.
- Render the steer as a user message at the point where it was injected, not
  where it was typed.
- Injection waits for a safe point. A long tool call can delay it well past
  T3's 2-second wait. After that wait, show the steer as pending rather than
  failed, until the update arrives.
- Capabilities: `supportsActiveSteering: true`,
  `activeSteeringAcceptsAttachments: true`,
  `activeSteeringInterruptsTools: false`.
- On `no_active_turn`, fall back to a new prompt or to T3's queue.

Backends: native providers get the steer at the next safe point, as above.
On the Claude Code runtime, Claude Code runs its own tool loop inside one jcode
step, so jcode can deliver the steer only when Claude Code's current turn ends
(point `D`). The model then continues with it inside the same `session/prompt`.
`urgent` has no effect there.

## 2. Subagents (`subagents`)

### `_jcode/subagent` (notification, agent → client)

One notification per change, with upsert semantics. Key it by `subagentId`,
create the child thread on first sight, and update it after that.

```json
{
  "sessionId": "session_parent",
  "subagentId": "session_fox_123",
  "source": "swarm",
  "childSessionId": "session_fox_123",
  "title": "Fix parser tests",
  "name": "fox",
  "status": "running",
  "rawStatus": "running",
  "progress": "running cargo test",
  "role": "agent",
  "model": "claude-opus-4-1",
  "provider": "claude-code",
  "todoProgress": { "completed": 2, "total": 5 }
}
```

| Field             | Type   | Notes |
|-------------------|--------|-------|
| `subagentId`      | string | Stable id. Use it as `nativeTaskId`. |
| `source`          | string | `swarm`: a jcode swarm worker. `tool`: a subagent tool call (Claude Code's `Task` or `Agent`, or jcode's `subagent`). |
| `status`          | string | `running`, `idle`, `completed`, `failed` or `cancelled`. These are the same values as `AcpAdapterV2SubagentUpdate.status`. |
| `rawStatus`       | string | `swarm` only. The daemon's own word, such as `ready`, `queued`, `crashed` or `rate_limited`. |
| `title`           | string | The task label, the friendly name, the tool's `description`, or `"Subagent"`. |
| `name`            | string | `swarm` only. Friendly name, such as `fox`. |
| `prompt`          | string | `tool` only, on the first update. The prompt given to the subagent. |
| `agentType`       | string | `tool` only. The `subagent_type` input. |
| `progress`        | string | `swarm`, while running or idle. Current detail line. |
| `result`          | string | Terminal states. `tool`: the subagent's own report. For Claude Code's `Agent`/`Task`, jcode removes the wrapping Claude Code adds for the parent model (tools-used note, `[Subagent hand-back]` frame and indent, `agentId` and `<usage>` trailers), as T3's Claude adapter does. `swarm`: the member's final detail line. |
| `error`           | string | `tool`, when the call failed. |
| `model`, `provider` | string | When known. |
| `role`            | string | `swarm` only: `agent` or `coordinator`. |
| `todoProgress`    | object | `swarm` only: `{completed, total}` of the worker's todo list. |
| `childSessionId`  | string | `swarm` only. A real jcode session id. |
| `parentToolCallId`| string | `tool` only. The ACP `toolCallId` of the call that runs the subagent. |
| `toolName`        | string | `tool` only. |

When it is sent:

- **`swarm`:** jcode workers this session spawned, that is swarm members whose
  report-back session is this session. jcode sends an update when a member
  appears and whenever its status, detail, model or todo progress changes.
  The daemon's 5-second status refresh is not forwarded unless something
  changed. A stopped worker leaves the swarm without a last status; jcode
  then sends one final update with `rawStatus: "removed"`, status `completed`
  if the worker was idle (otherwise `cancelled`), and its last detail as
  `result`.
- **`tool`:** `running` when the tool call starts executing (its input is
  complete), then `completed` or `failed` when it ends. A Claude Code `Agent`
  launched in the background ends its tool call with only a launch
  acknowledgement; it stays `running` until its background task (section 3,
  kind `subagent`, `taskId` = Claude Code's agentId) finishes, and then
  `result` is that task's output preview.

Status mapping for `swarm`:

| Daemon status | `status` |
|---------------|----------|
| `completed`, `done` | `completed` |
| `failed`, `crashed` | `failed` |
| `stopped`, `cancelled`, `closed`, `disconnected` | `cancelled` |
| `ready`, `idle` | `idle` (the worker finished its turn and waits for instructions) |
| anything else | `running` |

### How T3 should render it

- Implement `extractSubagentUpdate`, or call `emitSubagent` from a
  `registerExtensions` handler, with `nativeTaskId = subagentId`, `prompt`
  (empty string when missing), `title`, `model`, `status`, `childSessionId`
  and `result`.
- For `source: "tool"`, set `suppressNormalTool` and link the subagent to the
  tool row through `parentToolCallId`. This is the same pattern as Claude Code
  subagents.
- Child timeline. For `swarm` workers, the child's own messages and tool calls
  are not streamed on this connection; jcode subscribes only to the parent
  session. To show the transcript, use the transcript backfill below.
- Capabilities: `supportsSubagents: true`, `exposesSubagentThreadIds: true`
  (swarm only), `emitsSubagentLifecycle: true`.

### Transcript backfill for `swarm` workers

`session/load {sessionId: childSessionId, cwd, mcpServers: []}` on a
`childSessionId` this connection reported (as `_jcode/subagent` with
`source: "swarm"`, under a session that is still loaded) replays the worker's
transcript. jcode does not attach to the worker:

- It reads the worker's own context through the daemon
  (`comm_read_context`, a read-only request, sent as the worker since its
  spawner is not necessarily a swarm coordinator). While the worker is still
  finishing a turn the daemon reports it busy and jcode retries, for up to 30
  seconds, so a load sent right after the worker turns `idle` returns the
  whole turn. If the daemon no longer hosts the worker, jcode reads its stored
  session instead (`jcode acp` and the daemon share a jcode home on one host).
- The transcript goes out as `session/update` frames under `childSessionId`,
  before the response: `user_message_chunk` and `agent_message_chunk` per
  message, each with a stable `messageId` (`<childSessionId>:history:<n>`),
  and each tool as `tool_call` (pending), `tool_call_update` (input) and
  `tool_call_update` (completed, with its output, plus `locations` and
  `diff` content for file tools). Other notes in the transcript, such as the
  worker's task instruction or a todo reminder, come as
  `agent_message_chunk`.
- The response is `{"_meta": {"jcode": {"readOnly": true}}}`, with no
  `configOptions`, `models` or `modes`. `session/resume` of a worker gives the
  same response without replaying.
- The worker is not touched: no tool-approval route, environment, questions,
  idle reader or cancel reach it from this connection, and it keeps running
  and taking instructions from its coordinator (the parent session's model,
  through jcode's `swarm` tool). Requests for `childSessionId` itself, such as
  `session/prompt` or `session/set_mode`, fail with "Unknown ACP session id".
  To instruct a worker, prompt the parent.
- Each call replays the full transcript again. Call it when the worker turns
  `idle` or terminal, and replace the child's earlier backfill rather than
  appending to it.
- An error means no transcript (unknown session or unreadable store). For a
  `childSessionId` jcode has not reported on this connection, `session/load`
  is the normal attach, which is not meant for workers.

Backend notes:

- **jcode native providers:** subagents are swarm workers, reported as
  `swarm`.
- **Claude Code runtime:** Claude Code's own `Task` and `Agent` calls are
  reported as `tool`, with prompt, title, status and the final result. Claude
  Code does not expose the subagent's inner turns to jcode, which only sees
  status lines such as "Subagent: Grep". So these child threads show the
  prompt and the result, but no inner tool calls. Background Claude Code
  subagents also appear as background tasks of kind `subagent` (section 3).
- swarm workers started from a Claude Code session are jcode sessions and are
  reported as `swarm`, as on native providers.

## 3. Background tasks (`background_tasks`)

### `_jcode/background_task` (notification, agent → client)

Upsert by `taskId`.

```json
{
  "sessionId": "session_x",
  "taskId": "bg_7",
  "status": "completed",
  "kind": "command",
  "label": "cargo test",
  "toolName": "bash",
  "durationSecs": 41.2,
  "exitCode": 0,
  "failureSummary": null,
  "outputPreview": "test result: ok. 212 passed"
}
```

| Field            | Type   | Notes |
|------------------|--------|-------|
| `taskId`         | string | Stable id. The agent can read the full output with `bg action="output" task_id=...`. |
| `status`         | string | `running`, `completed` or `failed`. A task superseded by a newer one is `completed`. |
| `kind`           | string | `command` (shell), `monitor`, `subagent` or `background_task` (anything else). These are T3's roster kinds. |
| `label`          | string | Display name. |
| `toolName`       | string | Progress and completion updates only. The tool that started it, such as `bash`. Claude Code tasks use `shell`, `subagent`, `monitor` or `workflow`. |
| `progress`       | object | Progress updates only: `{percent: number \| null, summary: string}`. |
| `durationSecs`   | number | Completion only. |
| `exitCode`       | number | Completion only, when the task had one. |
| `failureSummary` | string | Failed completion only: the first error line jcode found. |
| `outputPreview`  | string | Completion only: the tail of the output. |

When it is sent:

1. `running` with `kind` and `label` when the task starts.
2. `running` with `progress` each time the task reports progress.
3. `completed` or `failed` when it ends.

Delivery: these notifications come from the daemon's session notifications.
During a `session/prompt` they are always forwarded. Between prompts they are
forwarded only when the ACP process also reads the session stream between
turns (that is separate work). Otherwise they arrive at the start of the next
prompt, in order.

### How T3 should render it

- Call `applyBackgroundTaskMutation({sessionId, taskId, status, output})` with
  `output = outputPreview` on completion, and
  `report = {kind, label, exitCode}`.
- Keep the row on the roster while `running`, with the progress summary as its
  detail. Show a completion notification item on `completed` or `failed`.
- `deferFinalizeForBackgroundWork`: jcode wakes itself when a task it started
  finishes (unless the task was started with `wake: false`). The result then
  arrives as a new turn on its own, not inside the prompt that started it.

Backends: jcode native background tasks (`bash` with `run_in_background`, the
`bg` tool, self-dev builds) and Claude Code runtime tasks (background shells,
subagents, monitors and workflows) use the same notification. For Claude Code
tasks there is no progress or exit code: only start and finish, with Claude
Code's own summary as the preview.

`ServerEvent::BackgroundToolResult` is not forwarded. It is the daemon's reply
to a client asking to move the running tool to the background (the TUI's
Ctrl+B), and it only reaches the client that asked. T3 has no such action yet.
If one is added, a `_jcode/background_tool` request can wrap
`Request::BackgroundTool`.

## 4. Account usage (`usage`)

### `_jcode/account_usage` (notification, agent → client, and request)

The same payload is used for the notification and for the request's result:

```json
{
  "sessionId": "session_x",
  "checkedAt": "2026-12-01T10:00:00Z",
  "accounts": [
    {
      "provider": "anthropic",
      "label": "work",
      "email": "me@example.com",
      "exhausted": false,
      "error": null,
      "windows": [
        { "id": "primary", "kind": "session", "windowDurationMins": 300,
          "label": "5h", "usedPercent": 35.0, "resetsAt": "2026-12-01T13:00:00Z" },
        { "id": "secondary", "kind": "weekly", "windowDurationMins": 10080,
          "label": "7d", "usedPercent": 12.5 },
        { "id": "Opus / week", "kind": "other", "label": "Opus / week",
          "usedPercent": 61.0, "resetsAt": "2026-12-04T00:00:00Z" }
      ]
    }
  ]
}
```

- `sessionId` is only present on the notification.
- `accounts` lists the OAuth accounts saved in jcode on the daemon host
  (`jcode login`): Anthropic and OpenAI. API-key profiles have no quota
  windows and are not listed. After a Claude Code CLI turn, the CLI's own
  login is listed too, labelled `Claude Code` (or `Claude Code (<instance>)`),
  with the windows from its last `rate_limit_event`: `five_hour` (session),
  `seven_day` (weekly) and a per-model window such as `seven_day_opus`
  (other). It has `checkedAt` (when the CLI reported) and no `email` or
  `error`. The list can be empty.
- Each window has the shape of T3's `ServerProviderUsageWindow`: `id`, `kind`
  (`session`, `weekly`, `monthly` or `other`), `label`, `usedPercent` (0 to
  100), and optional `resetsAt` and `windowDurationMins`.
- `error` is a safe status line, such as
  `"Couldn't fetch usage (429: lookup throttled)"`. When it is set, windows may
  hold the last known values, for display only.
- `exhausted: true` means the account is at a hard limit now.

When it is sent:

- The notification is sent after every `session/prompt` that ran a model
  turn ends, whether it succeeded or failed. Slash-command prompts that only
  ran a jcode command do not send it.
- The request `_jcode/account_usage` (params `{}`, or `{sessionId}`) returns the
  same payload on demand, for a status probe or when the panel opens.

The daemon caches usage for 30 seconds, and each provider endpoint for 5
minutes. Polling more often returns cached data and costs nothing.

### How T3 should render it

- Add a usage hook for the jcode flavor that calls
  `snapshot.applyUsageLimits({windows, checkedAt, authLabel})`, the way
  `ClaudeDriver` and `CodexDriver` do. There is no generic ACP path to the
  panel today.
- With several accounts, either show the account whose provider matches the
  session's current model, or prefix each window label with the account
  label and set `providerIds`.
- Call `_jcode/account_usage` once when the provider snapshot is built, so the
  panel is filled before the first turn.
- With an empty `accounts` list, mark the panel `unavailable` rather than
  showing 0%.

On the Claude Code runtime, the CLI's windows appear only after its first
turn in the daemon's lifetime, because the CLI reports them with each turn
and jcode has no way to ask for them earlier. Rate-limit rejections from
Claude Code also reach T3, through the prompt error below.

`TokenUsage` (context fill) is already sent as the standard
`session/update` `usage_update {used, size}`, and per-turn token totals go in
the `session/prompt` result's `usage`. Neither needs the extension.
`ModelUsageUpdated` counts how often each model is chosen, not quota, so it is
not forwarded.

## 5. Rate-limit errors

When a turn fails on a usage or rate limit, the `session/prompt` error carries
`data`. No opt-in is needed: `data` is standard JSON-RPC and other clients
ignore it.

```json
{
  "jsonrpc": "2.0", "id": 7,
  "error": {
    "code": -32000,
    "message": "Claude usage limit reached. Resets at 3pm.",
    "data": {
      "jcode": {
        "kind": "usage_limit",
        "retryAfterSecs": 5400,
        "resetsAt": "2026-12-01T15:00:00Z",
        "serverResumes": false
      }
    }
  }
}
```

- `kind` is `usage_limit` whenever the daemon knows when the limit lifts. That
  covers provider 429 `retry-after`, Claude Code `rate_limit_event`
  rejections and subscription limits.
- `serverResumes: true` means jcode itself will continue the turn after the
  reset. T3 should show "resumes automatically" and not offer a retry button.

In T3, implement the flavor's `promptFailure`. When
`error.data.jcode.kind === "usage_limit"`, return
`{class: "usage_limit", message, code: "usage_limit", retryable: true, resetAt: resetsAt}`.
Then refresh the panel with `_jcode/account_usage`.

## What T3 must implement

1. A jcode flavor in `provider-acp-registry`, selected by `agentInfo.name`. Its
   `clientCapabilitiesMeta` is
   `{jcode: {extensions: ["steer", "subagents", "background_tasks", "usage"]}}`.
2. `steering.send` through `_jcode/steer`, and `injectedSteerId` from
   `_jcode/steer_update`, plus the steering capability flags.
3. In `registerExtensions`, handlers for `_jcode/subagent` (emitSubagent),
   `_jcode/background_task` (applyBackgroundTaskMutation) and
   `_jcode/account_usage` (the usage-limits snapshot).
4. `promptFailure` that maps `data.jcode.kind === "usage_limit"`.
5. Optionally, `session/load` of a swarm child's `childSessionId` to backfill
   its transcript.
