# Status command: your own rows above the prompt

`[display] status_command` lets a program you choose draw up to four rows
between the transcript and the prompt, with buttons that run slash commands,
copy text or report back to the program.

```toml
# ~/.jcode/config.toml
[display]
status_command = "~/bin/my-status"
```

The command line is parsed shell-style (quotes and backslash escapes work) but
executed directly, not through a shell, like the [lifecycle hooks](HOOKS.md).
A leading `~/` in the program path is expanded. Changing the setting takes
effect without a restart.

## Lifetime

Each TUI client runs one process for the session it shows, in the session's
working directory, with `JCODE_STATUS_SESSION_ID` set. Switching sessions stops
the process and starts a new one. Closing stdin means the program should exit.
Jcode also kills it, but not when the terminal is closed or Jcode itself is
killed, and never the children it started, so use `exec` in wrapper scripts. The
program cannot read from the terminal.

A program can keep running and print a line whenever something changes, or print
once and exit. The last rows stay up after an exit and the program is started
again at most every ten seconds. If it exits without printing anything, no rows
are shown. stderr is discarded, and other problems go to the Jcode log.

The command does not run in replays or in SSH-attached clients, where it would
describe the local machine instead of the session's host.

## Output

One JSON object per line, at most 64 KiB. Each line replaces all rows, so
`{"rows": []}` hides them.

```json
{"rows": [[
  {"text": "● main", "tone": "accent"},
  {"text": "3 failing", "tone": "error", "click": "failures"},
  {"fill": true},
  {"text": "Review", "submit": "/review"},
  {"text": "Copy", "copy": "3 tests failing on main"}
]]}
```

| Item field | Meaning |
| --- | --- |
| `text` | What to show. Control characters are removed. |
| `tone` | `dim`, `accent`, `success`, `warning` or `error`. Anything else is plain text. |
| `submit` | On click, run this slash command. During a turn it waits for the turn to end. A draft in the prompt is kept. Text that does not start with `/` is ignored. |
| `copy` | On click, copy this text. |
| `click` | On click, write `{"click":"<value>"}` as one line to the program's stdin. |
| `fill` | Push the items after this one to the right edge. |

Rows never wrap. In a narrow window the left side is shortened with an ellipsis
first, so buttons after a `fill` stay reachable. Rows are hidden in windows
under 12 lines. Clicks need `[display] mouse_capture = true`, the default.

## Example

```bash
#!/usr/bin/env bash
# ~/bin/my-status: branch and dirty file count, refreshed every few seconds
while sleep 3; do
  branch=$(git branch --show-current 2>/dev/null) || exit 0
  printf '{"rows":[[{"text":"%s","tone":"accent"},{"text":"%s changed","tone":"dim"}]]}\n' \
    "$branch" "$(git status --porcelain | wc -l)"
done
```
