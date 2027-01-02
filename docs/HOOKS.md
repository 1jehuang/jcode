# Lifecycle Hooks

jcode can run external commands at well-defined lifecycle points so other
programs can observe or gate agent behavior without forking jcode. Hooks
complement the [spawn hook](SPAWN_HOOK.md) (which controls *where headed
sessions appear*); lifecycle hooks tell you *what is happening inside them*.

## Configuration

```toml
# ~/.jcode/config.toml
[hooks]
turn_start    = "~/bin/jcode-turn-busy"       # observer
turn_end      = "~/bin/jcode-turn-notify"     # observer
session_start = ""                            # observer
session_end   = ""                            # observer
pre_tool      = "~/bin/jcode-tool-policy"     # gate
post_tool     = ""                            # observer
post_tool_feedback = "~/bin/jcode-vale"       # feeds output back to the model
pre_tool_timeout_ms = 5000
post_tool_feedback_timeout_ms = 10000
```

All eight command keys (`pre_tool_transform`, `turn_start`, `turn_end`,
`session_start`, `session_end`, `pre_tool`, `post_tool`, and
`post_tool_feedback`) accept either a command string or an array of strings.
Independent plugins can share an event without a dispatcher:

```toml
[hooks]
turn_end = ["~/bin/jcode-turn-notify", "~/bin/jcode-event-log"]
pre_tool = ["~/bin/jcode-tool-policy", "~/bin/jcode-audit-policy"]
```

Empty or whitespace-only commands are skipped. Observer commands are spawned
in declaration order but run independently, so completion order is unspecified.
Gate commands run sequentially in declaration order, even after a block, and
the first blocking result is returned. Transformers and feedback hooks also
run sequentially in declaration order, as described below.

Env overrides (always win; empty value disables a config hook):
`JCODE_HOOK_TURN_START`, `JCODE_HOOK_TURN_END`, `JCODE_HOOK_SESSION_START`, `JCODE_HOOK_SESSION_END`,
`JCODE_HOOK_PRE_TOOL`, `JCODE_HOOK_POST_TOOL`, `JCODE_HOOK_PRE_TOOL_TIMEOUT_MS`,
`JCODE_HOOK_POST_TOOL_FEEDBACK`, `JCODE_HOOK_POST_TOOL_FEEDBACK_TIMEOUT_MS`,
`JCODE_HOOK_PRE_TOOL_TRANSFORM`, `JCODE_HOOK_PRE_TOOL_TRANSFORM_TIMEOUT_MS`.
Command overrides accept a command string or a TOML array of strings, for
example `JCODE_HOOK_TURN_END='["notify-one", "notify-two"]'`.

## Common contract

- The hook command line is parsed shell-style (quotes and backslash escapes
  work) but executed **directly**, not through a shell. A leading `~/` in the
  program path is expanded.
- The hook runs in the session working directory when known.
- Every hook receives:

| Variable | Meaning |
| --- | --- |
| `JCODE_HOOK_EVENT` | `turn_start`, `turn_end`, `session_start`, `session_end`, `pre_tool`, `post_tool`, `post_tool_feedback`, `pre_tool_transform` |
| `JCODE_HOOK_SESSION_ID` | Session the event belongs to |
| `JCODE_HOOK_CWD` | Session working directory |
| `JCODE_HOOK_PAYLOAD` | JSON object mirroring all fields (capped at 16 KB) |
| `JCODE_HOOKS_DISABLED` | Always `1`; suppresses hooks in nested jcode calls (recursion guard) |

## Observer hooks

`turn_start`, `turn_end`, `session_start`, `session_end`, and `post_tool` are
**observers**: spawned detached, fire-and-forget. The agent does not wait for
their completion; failures are only logged.

### `turn_start`

Fires before model generation and the first tool call in the `chat` entrypoint
(which uses the streaming turn loop) and one-shot `run` path. Extra fields:
`JCODE_HOOK_MODEL` and `JCODE_HOOK_SOURCE` (`chat` or `run`, respectively).

There are no distinct `resume` or `ambient` source values dispatched by the
current implementation. Those labels in older config comments are not a
runtime guarantee.

### `turn_end`

Fires when an agent turn completes (streaming turn path, which covers TUI,
desktop, swarm workers, and headless sessions, plus one-shot `jcode run`).

Extra fields: `JCODE_HOOK_STATUS` (`ok`/`error`), `JCODE_HOOK_DURATION_MS`,
`JCODE_HOOK_MODEL`, `JCODE_HOOK_LAST_ASSISTANT_TEXT` (first 4000 chars),
`JCODE_HOOK_PROMPT_TOKENS`, `JCODE_HOOK_INPUT_TOKENS`,
`JCODE_HOOK_OUTPUT_TOKENS`, `JCODE_HOOK_CACHE_READ_TOKENS`,
`JCODE_HOOK_CACHE_WRITE_TOKENS`, and
`JCODE_HOOK_ERROR` (on failure).

Plain, JSON and NDJSON runs report totals for the current turn, not the last
response or the resumed session. `PROMPT_TOKENS` counts cached input once.
`INPUT_TOKENS` retains the provider's native convention, which may include or
exclude cached tokens. Missing, partial or mirrored responses prevent complete
turn totals, so the hook omits the token fields. Prompt and cache fields also
require that metric on every response. A reported zero is preserved.

### `session_start` / `session_end`

`session_start` fires when an agent session becomes active, with
`JCODE_HOOK_SOURCE` = `create` (brand new), `attach` (existing session object
attached), or `resume` (restored by id). `session_end` fires on normal close
(`JCODE_HOOK_SOURCE=close`).

### `post_tool`

Fires after every tool call. Extra fields:

| Variable | Meaning |
| --- | --- |
| `JCODE_HOOK_TOOL_NAME` | Resolved tool name |
| `JCODE_HOOK_TOOL_CALL_ID` | Provider tool call id |
| `JCODE_HOOK_TOOL_INPUT` | Tool input JSON (capped at 16 KB) |
| `JCODE_HOOK_TOUCHED_PATHS` | Newline-separated absolute paths named by the input (`file_path`, `path`, `paths`, `apply_patch` headers, ...) |
| `JCODE_HOOK_STATUS` | `ok` / `error` |
| `JCODE_HOOK_DURATION_MS` | Tool execution time |
| `JCODE_HOOK_OUTPUT_BYTES` | Output size (on success) |
| `JCODE_HOOK_ERROR` | Error message (on failure) |

`JCODE_HOOK_TOUCHED_PATHS` is derived from the tool input, so it lists paths a
tool was asked to read or write. It does not track files a `bash` command
happened to modify.

## Feedback hook: `post_tool_feedback`

`post_tool_feedback` runs **synchronously after every successful tool call**
and can add text to the result the model sees. It gets the same env fields as
`post_tool` plus the full tool input JSON on stdin.

- Trimmed **stdout** is appended to the tool result under a
  `[post_tool_feedback]` marker (capped at 8 KB per hook). Empty stdout adds
  nothing.
- The exit code is ignored, since linters usually exit non-zero when they
  report findings. Stderr is discarded.
- Timeouts (`post_tool_feedback_timeout_ms`, default 10s) and spawn failures
  add nothing and are logged.
- Multiple hooks run in declaration order and their outputs are concatenated.

Keep it fast and filter early: it runs on every tool call, including reads.

```bash
#!/usr/bin/env bash
# ~/bin/jcode-vale: lint prose the agent just wrote
case "$JCODE_HOOK_TOOL_NAME" in
  write|edit|multiedit|apply_patch) ;;
  *) exit 0 ;;
esac
while IFS= read -r path; do
  case "$path" in
    *.md|*.mdx|*.txt|*.rst) [ -f "$path" ] && vale --output=line "$path" ;;
  esac
done <<<"$JCODE_HOOK_TOUCHED_PATHS"
exit 0
```

## Gate hook: `pre_tool`

`pre_tool` runs **synchronously before every tool call** and can block it:

- The hook receives `JCODE_HOOK_TOOL_NAME` plus the full tool input JSON on
  **stdin** (and a 16 KB-truncated copy in `JCODE_HOOK_TOOL_INPUT`).
- **Exit 0**: allow the call.
- **Exit 2**: block the call. The hook's stderr (trimmed, capped at 2000
  chars) is returned to the model as the tool error, so the model can adapt.
- **Anything else fails open** with a logged warning: other exit codes,
  timeout (`pre_tool_timeout_ms`, default 5s), missing binary, spawn errors.

### JSON output (Codex/Claude compatible)

On exit 0 a gate may print one JSON object on stdout. Non-JSON stdout is
ignored, so plain exit-code scripts keep working. Recognized fields:

```json
{
  "hookSpecificOutput": {
    "permissionDecision": "deny",
    "permissionDecisionReason": "rm -rf is not allowed",
    "updatedInput": { "command": "ls" },
    "additionalContext": "note shown to the model"
  },
  "systemMessage": "also shown to the model"
}
```

- `permissionDecision: "deny"` (or legacy top-level `"decision": "block"`
  with `reason`) blocks the call with that reason.
- `permissionDecision: "ask"` also blocks, with a "requires user approval"
  reason. jcode has no interactive approval prompt for hooks yet.
- `updatedInput` (an object) replaces the tool input. With several gates,
  later gates receive the rewritten input. A block discards rewrites.
- `additionalContext` and `systemMessage` are appended to the tool result
  (or block error) under a `[pre_tool context]` marker.

Fail-open is deliberate: a broken policy script should degrade to "no policy"
rather than brick every session. If you need fail-closed semantics, make the
hook itself robust (it is your trust boundary, not jcode).

## Tool-input transformers: `pre_tool_transform`

Transformers are synchronous external plugins that can replace a tool's JSON
input before it is validated and executed. Configure one or more in order:

```toml
[hooks]
pre_tool_transform = ["~/.jcode/plugins/rtk-transform"]
pre_tool_transform_timeout_ms = 500
```

Each transformer receives the current complete tool-input JSON on stdin and
`JCODE_HOOK_TOOL_NAME`, `JCODE_HOOK_SESSION_ID`, and `JCODE_HOOK_CWD` in its
environment. It may print a replacement JSON object to stdout. Empty stdout,
invalid JSON, a non-zero exit, a spawn error, or a timeout leaves the input
unchanged. This fail-open contract makes optional integrations safe to enable.

Transformers compose in configuration order and run before the `pre_tool`
policy gate, so policies evaluate the final transformed input. Keep plugins
small and tool-specific. For example, an RTK plugin should only change
`bash.command` when `rtk rewrite` returns a replacement.

### Example policy script

```bash
#!/usr/bin/env bash
# ~/bin/jcode-tool-policy
# stdin: tool input JSON. Env: JCODE_HOOK_TOOL_NAME, JCODE_HOOK_SESSION_ID...
input=$(cat)

case "$JCODE_HOOK_TOOL_NAME" in
  bash)
    if grep -qE 'rm -rf /([^a-zA-Z]|$)|mkfs|dd if=' <<<"$input"; then
      echo "blocked: destructive shell command" >&2
      exit 2
    fi
    ;;
  write|edit)
    if grep -q '"file_path":"/etc/' <<<"$input"; then
      echo "blocked: writes to /etc are not allowed" >&2
      exit 2
    fi
    ;;
esac
exit 0
```

## Example: tmux status + desktop notification on turn end

```bash
#!/usr/bin/env bash
# ~/bin/jcode-turn-notify
if [ "$JCODE_HOOK_STATUS" = ok ]; then icon=✅; else icon=❌; fi
tmux display-message "jcode $icon ${JCODE_HOOK_SESSION_ID:0:12}" 2>/dev/null
notify-send "jcode turn $JCODE_HOOK_STATUS" \
  "${JCODE_HOOK_LAST_ASSISTANT_TEXT:0:120}" 2>/dev/null
exit 0
```

## Example: JSON event log of all hook activity

Point several hooks at one script and fan out on `JCODE_HOOK_EVENT`:

```bash
#!/usr/bin/env bash
# ~/bin/jcode-event-log
echo "$JCODE_HOOK_PAYLOAD" >> ~/.local/state/jcode-events.jsonl
```

```toml
[hooks]
turn_end      = "~/bin/jcode-event-log"
session_start = "~/bin/jcode-event-log"
session_end   = "~/bin/jcode-event-log"
post_tool     = "~/bin/jcode-event-log"
```

## Design notes

- Hook lookups are config-driven and re-read on config reload; you can add or
  change hooks without restarting jcode.
- Hot paths (`pre_tool`/`post_tool`) check whether a hook is configured before
  building any payload, so unconfigured hooks cost ~nothing.
- The recursion guard (`JCODE_HOOKS_DISABLED=1`) means a hook may safely call
  `jcode` CLI commands without re-triggering hooks in that nested process.


## Plugin command hooks

Enabled plugins can supply `hooks/hooks.json` or a `hooks` declaration in
`.claude-plugin/plugin.json`. Discovery reads enabled roots for the session's
working directory; listing and installation do not run hooks. Manifest hook
paths must remain inside the plugin, and canonical aliases are loaded once.

```json
{
  "hooks": {
    "PreToolUse": [{
      "matcher": "^Bash$",
      "hooks": [{
        "type": "command",
        "command": "\"$CLAUDE_PLUGIN_ROOT/hooks/policy.sh\"",
        "timeout": 5
      }]
    }]
  }
}
```

The shell example uses Unix syntax; use the host shell's variable syntax on
Windows, or an `args` array for platform-independent substitutions.

`SessionStart`, `SessionEnd` and successful `PostToolUse` calls are observers.
Their stdout cannot block a tool or inject model context. `PreToolUse` supports
exit 2 or JSON denial, approval requests that block, and object-valued
`hookSpecificOutput.updatedInput` rewrites. Native policy gates still run and
receive the rewritten input. Invalid rewrite types block the call. Pre-tool
context uses the same bounded JSON fields as native hooks.

Each command receives JSON on stdin, including `hook_event_name`, `session_id`,
`cwd` and, for tool events, `tool_name` and `tool_input`. Post-tool observers also
receive the complete textual `tool_response`; the native environment prefix
remains truncated as before. Plugin observers share two workers and a queue of
16 events. A full queue drops the newest event with a warning. An event whose
retained payload, commands and client environment exceed 1 MiB is also dropped
with a warning, without truncating JSON. Pre-tool gates run synchronously and
are unaffected by observer saturation. Definitions are discovered once per
dispatch; current enabled roots are checked again before each command starts.
Both native and Claude tool names can match the regular expression. An `args`
array launches a program directly with literal
arguments; without it, `command` runs through the platform shell.

`CLAUDE_PLUGIN_ROOT` names cached code. `CLAUDE_PLUGIN_DATA` names the plugin's
private persistent directory, prepared only for a matching execution. Child
processes receive the initiating client's terminal identity and the recursion
guard. Root/data substitutions in argument arrays are expanded once and do not
match longer variable names.

Timeouts use seconds (positive, finite, up to 3600), defaulting to the configured
native pre-tool timeout. Stdin writing and both output pipes share that deadline.
The shared runner from #2032 retains at most 1 MiB per captured output stream
and drains excess bytes within the deadline. Truncated gate stdout blocks the
call rather than running an unapplied rewrite. Execution errors and timeouts
follow the native command-hook fail-open policy. Unix cleanup stops the hook's
process group on timeout or cancellation. Windows currently guarantees only
direct-child cleanup; native Windows was not validated for this integration.

Stop, prompt, agent, HTTP and asynchronous hooks are diagnosed and skipped
because this integration does not provide their lifecycle contracts.
