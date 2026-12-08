# Status Line Command

jcode can show the output of your own command as extra rows directly under the
input line, like Claude Code's `statusLine.command`. Use it for anything the
built-in status line does not show: loaded skills, the current ticket, a
deploy state, a clock.

## Configuration

```toml
# ~/.jcode/config.toml
[display]
status_line_command = "~/bin/jcode-statusline --compact"
status_line_timeout_ms = 1000   # default 1000, clamped to 50..30000
status_line_refresh_ms = 5000   # optional; unset = rerun on events only, minimum 1000
status_line_max_rows = 2        # default 2, clamped to 1..8
```

The feature is off while `status_line_command` is unset or blank. A value of
the wrong type (for example a string timeout) is ignored with the default used
instead; it does not discard the rest of the config file.

The command line is split like `[hooks]` commands: whitespace separates
arguments, quotes group them, a backslash escapes the next character, and a
leading `~/` expands to the home directory. It is not run through a shell. On
Windows, write paths with forward slashes (`C:/tools/statusline.py`) or inside
single quotes, because an unquoted backslash is an escape.

The command runs in the session working directory when that directory exists on
this machine (a remote session's directory may not), otherwise in jcode's own
working directory. It gets `COLUMNS` and `LINES` set to the terminal size and
`JCODE_HOOKS_DISABLED=1`, as hooks do.

## When it runs

The TUI runs the command off the render thread:

- once when the status line is first enabled;
- after the transcript changes (a turn ends, a tool result arrives), the
  session switches, the provider, model or reasoning effort changes, the
  terminal is resized, or `status_line_command` changes in the config,
  debounced by 300 ms;
- every `status_line_refresh_ms`, only when that key is set. Values below 1000
  are raised to 1000. The interval is checked on UI ticks, so while the UI is
  idle for a long time the actual period can stretch to the idle tick of about
  5 seconds.

Without `status_line_refresh_ms` the command never runs on a timer. If the
output depends on the clock, set it.

At most one run is in flight at a time. A result that arrives after the session
or the command has changed is discarded.

## Input

The command receives one JSON object on stdin, then EOF:

```json
{
  "session_id": "session_fox_1796311171269_3eda383d765d7f05",
  "session_file": "/home/me/.jcode/sessions/session_fox_1796311171269_3eda383d765d7f05.json",
  "cwd": "/home/me/project",
  "workspace": {
    "current_dir": "/home/me/project",
    "project_dir": "/home/me/project"
  },
  "jcode_home": "/home/me/.jcode",
  "provider": "Anthropic",
  "model": {
    "id": "claude-opus-4-6",
    "display_name": "claude-opus-4-6"
  },
  "version": "1.4.0",
  "effort": { "level": "high" },
  "context_window": {
    "context_window_size": 200000,
    "used_percentage": 25.0,
    "remaining_percentage": 75.0
  },
  "columns": 160,
  "skills": ["review", "debug"]
}
```

| Field | Type | Meaning |
|---|---|---|
| `session_id` | string or null | Current session. |
| `session_file` | string or null | Absolute path of the session snapshot, in jcode's own format. New messages may sit in the sibling `<id>.journal.jsonl` until the next checkpoint. |
| `cwd` | string or null | Session working directory. |
| `workspace.current_dir` | string or null | Same as `cwd`. |
| `workspace.project_dir` | string or null | Same as `cwd`; jcode has no separate project root. |
| `jcode_home` | string or null | jcode data directory (`JCODE_HOME` or `~/.jcode`) as seen by the client. |
| `provider` | string or null | Provider display name. |
| `model` | object or null | `id` is the model id; `display_name` is currently the same string. |
| `version` | string | jcode version. |
| `effort` | object or null | `level` is the current reasoning effort. Null when unknown. |
| `context_window` | object or null | Null when the window size is unknown. `context_window_size` is in tokens. `used_percentage` and `remaining_percentage` are null until the provider has reported usage for the current context, and are rounded to one decimal. |
| `columns` | number | Terminal width in cells, 0 when unknown. |
| `skills` | array of strings | Skills loaded in this session as far as the client knows, in load order: `skill_manage` `load`/`read` calls in the loaded transcript, then the active `/skill`. Parse `session_file` for the full history. |

Fields may be added later; ignore keys you do not know. Under `jcode --ssh`,
`session_file` and `jcode_home` are built on the client and may name paths that
do not exist locally.

## Output

Each line of stdout becomes one row, up to `status_line_max_rows`. ANSI SGR
sequences (bold, dim, italic, underline, reverse, the 16 basic colors, 256-color
and 24-bit colors) are kept. Other escape sequences and control characters are
removed and a tab becomes a space, so one line is always one row. Rows wider
than the terminal are cut with an ellipsis. Only the first 16 KB of stdout is
used; the rest is read and discarded, so a long output does not fail the run.

Nothing is shown, and input and rendering are never blocked, when the command:

- cannot be started,
- does not exit within `status_line_timeout_ms` (it is killed, together with
  any process it started),
- exits with a non-zero status, or
- prints nothing.

stderr is discarded. On Windows the command is started without a console
window.

The command's whole process tree is killed when a run ends, so background
processes it leaves behind do not survive. Once the command itself has exited,
jcode waits at most 200 ms for any remaining stdout and shows what arrived, so a
child that inherited stdout cannot blank the row until the timeout.

## Example

```sh
#!/bin/sh
# ~/bin/jcode-statusline: model and loaded skills
input=$(cat)
model=$(printf '%s' "$input" | jq -r '.model.display_name // empty')
skills=$(printf '%s' "$input" | jq -r '.skills | map("/" + .) | join(" ")')
printf '\033[2m%s\033[0m  \033[32m%s\033[0m\n' "$model" "$skills"
```

A Python version for Windows, where `jq` is rarely installed:

```toml
status_line_command = "py -3 C:/Users/me/bin/jcode_statusline.py"
status_line_timeout_ms = 2000
```

```python
import json
import sys

data = json.load(sys.stdin)
skills = " ".join("/" + s for s in data.get("skills", []))
used = (data.get("context_window") or {}).get("used_percentage")
ctx = "" if used is None else f"  ctx {used:.0f}%"
print(f"{(data.get('model') or {}).get('display_name', '')}{ctx}  {skills}")
```

## Compatibility with Claude Code

The stdin JSON uses the same field names and shapes as the input of Claude
Code's [`statusLine`](https://code.claude.com/docs/en/statusline) command for
these fields: `session_id`, `cwd`, `workspace.current_dir`,
`workspace.project_dir`, `model.id`, `model.display_name`, `version`,
`effort.level` and `context_window.{context_window_size, used_percentage,
remaining_percentage}`. A script that only reads those fields runs unchanged.

Differences:

- `session_file` is jcode's own session format. It is not `transcript_path`
  and is not named that, because a Claude transcript parser would misread it.
- `provider`, `jcode_home`, `columns` and `skills` are jcode-only.
- Not provided: `transcript_path`, `cost`, `rate_limits`, `exceeds_200k_tokens`,
  `output_style`, `vim`, `agent`, `worktree` and the other Claude-specific
  fields. A missing key is not an error in jcode; read it defensively.
- `workspace.added_dirs` and the git fields under `workspace` are not provided.
- The command is not run through a shell. A Claude one-liner such as
  `jq -r '.model.display_name' | ...` must become a script, and a `.sh` file
  needs `bash script.sh` as the command. Claude's `padding` and
  `hideVimModeIndicator` have no equivalent.
- The default timeout is 1 second and a run that exceeds it is killed. Claude
  documents no timeout.
- `status_line_refresh_ms` is in milliseconds with a minimum of 1000; Claude's
  `refreshInterval` is in seconds. Both are off unless set.
- A new trigger while a run is in flight waits for that run instead of
  cancelling it.
- OSC 8 hyperlinks and other non-SGR escapes, including DCS and APC strings,
  are stripped.

On Windows, write the command with forward slashes and give Python scripts
`status_line_timeout_ms = 2000`: a cold `py -3` start can take close to a
second.
