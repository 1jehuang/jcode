# jcode-emacs

Emacs front end for `jcode`, speaking the harness API v1 over
`jcode api-bridge --stdio` (NDJSON) or an existing Unix API socket.

Requires GNU Emacs 27.1+ (built-in libraries only, no third-party
dependencies). GNU/Linux and macOS; Windows is not supported because the
bridge is Unix-only.

## Install / load

```elisp
(add-to-list 'load-path "/path/to/jcode/emacs-ui")
(add-to-list 'load-path "/path/to/jcode/emacs-ui/lisp")
(require 'jcode-emacs)
```

Or add `emacs-ui/` to `load-path`; `(require 'jcode-emacs)` adds its
bundled `lisp/` directory automatically.

## Quick start

1. Run `M-x jcode-emacs`. Interactively it connects to `jcode` (stdio by
   default), performs the `hello` handshake, then takes you to a session
   UI: if visible daemon sessions exist it opens the session picker
   (`M-x jcode-emacs-session-picker`, `C-c j s`); otherwise it creates a
   new session in `default-directory` (`M-x jcode-emacs-new-session`,
   `C-c j n`; prefix arg prompts for a directory). `C-c j d`
   (`M-x jcode-emacs-set-working-directory`) switches directories by
   creating a new session in the chosen directory and replacing the
   current session.
2. Opening/attaching/creating a session shows two buffers in the current
   frame: the read-only transcript on top and the input area below, with
   focus in the input buffer so you can type and press `RET` to send.
   Each Emacs keeps **one** jcode session: creating, restoring or
   switching sessions first closes the current transcript/input pair and
   stops its bridge, so only one session buffer pair and one
   `api-bridge` process remain.
   The input area defaults to about 20% of the window height (customize
   `jcode-emacs-input-window-height` for a fraction or line count).
   - Transcript buffer: `*jcode: <title> (<short-id>)*`.
   - Input buffer: `*jcode-emacs-input:<session-id>*`.
   - Header lines are split to avoid duplication: the transcript header
     shows `[title] · <status glyph> status (phase) · ctx · in/out ·
     <background progress>` (plus the paused-follow hint while follow is
     paused); the input header shows only `◆ provider/model (effort) ·
     working_dir`. For an untitled session whose display title falls back
     to `working_dir`, the transcript title uses only the directory
     basename (`[proj]`) so the full path is never repeated there. Both
     headers are refreshed together by the same render pass and are empty
     when there is no session.
   - To switch to either buffer manually, use `C-x b` and type `*jcode`
     to complete (buffer names start with `*` and are hidden from
     `M-x list-buffers` by default unless you show all buffers).
3. From a transcript/input buffer, `C-c j` is the command prefix
   (`C-c j h` shows the full command index). `C-c j e` or
   `M-x jcode-emacs-focus-input` jumps back to the current session's
   input buffer. The prefix is buffer-local only and never overwrites a
   global binding; customize `jcode-emacs-prefix` (nil disables it). If
   you `setq` it directly rather than via Customize, call
   `M-x jcode-emacs-install-keybindings` to apply.
   `C-c j L` (`M-x jcode-emacs-restore-layout`) restores the canonical
   window layout from any buffer: transcript above, input below, focus
   in the input buffer, and the side window back on the configured side
   unless you hid it.
4. Input buffer: `RET` sends, `M-RET`/`C-j` inserts a newline, `M-p`/`M-n`
   walks the send history. Transcript buffer: `TAB` folds/unfolds cards
   and reasoning blocks. Completed tool output (including tool cards
   rebuilt from session history) and reasoning fold by
   default; `C-c j E` expands all folds and `C-c j X` collapses all folds.
   Transcript windows at the bottom follow new
   output; scrolling into history pauses follow and shows a header hint.
   `C-c j b` returns to the bottom and resumes following.
5. Right side window: `C-c j S` toggles a side window showing the current
   source (`side-panel` by default), `C-c j C` cycles sources
   (`side-panel` → `todo` → `treemacs`), `C-c j +` widens it by 4 columns
   (`C-u -4 C-c j +` narrows; initial width/side are
   `jcode-emacs-side-window-width` / `jcode-emacs-side-window-side`), and
   `C-c j T` opens the treemacs source directly (requires the optional
   `treemacs` package; otherwise a readable error is shown). Selecting a
   file in the treemacs side window opens it in a popup window instead
   of replacing the transcript/input windows. Incoming
   `side_panel_state` updates still refresh the buffer but never pop the
   side window back up after you hide it.
6. Model switching: `C-c j m` always refreshes `list_models` and prompts
   with `provider/model` candidates annotated with `[current]` and
   availability (for example `unavailable: no API key`); the choice is
   applied with `set_model` and the header line updates from
   `model_info`. `C-c j D` shows the current model and all routes from
   `runtime_info` in `*jcode-models*` (`g` refreshes, `q` closes); errors
   are reported in the transcript and minibuffer without losing input.
7. Floating read-only info windows: `C-c j O` opens `*jcode-overview*`
   (session/runtime/model/context/todo/side-panel summary), `C-c j M`
   opens `*jcode-memory*` (sends `runtime_command` `"memory"` and shows
   its `message`/`data`), and `C-c j G` opens `*jcode-commits*` (local
   `git log` for the session working directory). In any info window `q`
   closes the window and `g` refreshes it; commit hashes can be copied
   with `M-w` or by pressing `RET` on the hash button.
   Interactive session open/switch automatically pops up the windows
   listed in `jcode-emacs-auto-info-windows` (default `'(overview)`),
   without taking focus from the input buffer.
   Info windows can also render as posframe child frames (true floating
   windows that never reflow your window layout): install the posframe
   package and set `jcode-emacs-use-posframe` to `t` (or `auto` to use
   it whenever available). Without posframe, or in terminal Emacs, info
   windows fall back to the normal split-window behavior.

In non-interactive/batch use, `(jcode-emacs)` only connects and performs
the handshake; it does not create or display session buffers.

## 折叠与展开

Transcript buffer 中的工具卡（运行时与历史重建）和思考块都可以折叠：
折叠态 header 以 `▸` 开头，展开态以 `▾` 开头（思考块沿用
`▸ 思考过程 · N 行` / `▾ 思考过程`）。折叠态工具卡行尾默认显示
`（TAB 展开）` 提示；设置 `jcode-emacs-fold-hint` 为 `nil` 可关闭该提示，
`▸`/`▾` 与操作方式保持不变。

- `TAB`：光标放在折叠行（工具卡 header 或思考块 header）任意位置切换折叠。
- `C-c j TAB`：与 `TAB` 等价，切换当前行折叠。
- `C-c j E`：展开当前会话中的所有折叠（运行时工具卡、历史卡、思考块）。
- `C-c j X`：折叠当前会话中的所有折叠。
- 鼠标 `mouse-1`：左键点击折叠行 header 即切换该折叠（通过 header 文本属性的
  keymap 实现，无需第三方包）。

在没有可折叠内容的行上按 `TAB` 不会报错，只在 echo area 提示
「此处没有可折叠内容；在折叠行上按 TAB」。

## 窗口布局与恢复

当前会话的规范布局是：**transcript 在上、input 在下、侧窗在右侧**
（侧窗位置/宽度由 `jcode-emacs-side-window-side` /
`jcode-emacs-side-window-width` 控制）。`input` 窗口高度由
`jcode-emacs-input-window-height` 决定（比例或行数，过小 frame 会
按 `window-min-height` clamp，不报错）。

如果执行了 `C-x 1`、`C-x 2` 或手工关掉了 input/侧窗，按 `C-c j L`
（`M-x jcode-emacs-restore-layout`）即可一键恢复：

1. 收拢当前 frame 的其它分屏（`delete-other-windows`）；
2. 当前窗口显示会话 transcript；
3. 按 `jcode-emacs-input-window-height` 在下方拆出 input 窗口；
4. 焦点进入 input 窗口，point 放到末尾，可直接输入；
5. 若该会话的侧窗已启用且未被隐藏，按原 source 在配置的一侧恢复；
   如果你用 `C-c j S` 隐藏过侧窗（`jcode-emacs--session-side-window-hidden`
   为 `t`），恢复布局不会擅自重新打开它，需要时再按 `C-c j S`。

`C-c j L` 可以在任意 buffer/窗口中调用，它会用当前会话
（`jcode-emacs-session-current`）而不是当前 buffer 作为目标；没有会话时
会提示先执行 `M-x jcode-emacs`。非交互/batch 调用只返回 input buffer，
不改变窗口布局。

`C-c j e`（`M-x jcode-emacs-focus-input`）只把焦点跳到 input buffer
（`pop-to-buffer`），不会收拢多余分屏，也不会恢复上下两窗的高度比例；
需要重建整套布局时用 `C-c j L`。

## 侧窗与 treemacs

侧窗可以用 `C-c j S` 开关、`C-c j C` 在 `side-panel` / `todo` /
`treemacs` 间切换，宽度用 `C-c j +` 调整，位置/默认宽度由
`jcode-emacs-side-window-side` / `jcode-emacs-side-window-width` 决定。
`treemacs` 是可选依赖：未安装时 `C-c j T` 或切换到 treemacs 源会给出
可读的 `user-error`，不会影响其它侧窗源。

在 jcode 的 treemacs 侧窗生效期间（`C-c j T` 或 `C-c j C` 切到
treemacs），`treemacs-mode-map` 的 `RET` / `TAB` / `<mouse-1>` 会临时
指向 `jcode-emacs-side-window-treemacs-visit`：

- **文件节点**：在新弹出的窗口里打开文件 buffer（`display-buffer` 弹出语义：
  不替换 transcript / input 窗口、不改变 `selected-window`，已打开的文件
  复用已有窗口不叠窗；frame 过小时降级为一条 message 而不报错）。
- **目录节点**：仍使用 treemacs 原有的展开/打开行为。
- 弹窗只是普通窗口，用 `quit-window`（`M-x quit-window` / `C-x 0`）关闭，
  关闭后窗口数回到打开前；文件 buffer 自身支持 `q` 时（如 info/special
  模式）按 `q` 也可关闭（普通文件多为 `fundamental-mode`，`q` 仍是自插入）。
  再次选中同一文件会复用原窗口，不会叠窗。

退出 treemacs 侧窗（`C-c j S` 隐藏）或切换到其它侧窗源后，
`treemacs-mode-map` 的原始绑定会自动恢复，不会污染全局 treemacs 配置。

## 信息窗

信息窗是只读的浮动 buffer，可在任意窗口里用 `q` 关闭、`g` 刷新：

- `C-c j O` / `M-x jcode-emacs-overview`：`*jcode-overview*`，展示会话、
  模型、上下文用量、todo、侧窗页面和 runtime routes 等本地状态。
- `C-c j M` / `M-x jcode-emacs-memory`：`*jcode-memory*`，发送
  `runtime_command` `"memory"` 并显示 `message`/`data`；无连接或 bridge
  不带 `runtime_commands` capability 时显示可读说明。
- `C-c j G` / `M-x jcode-emacs-commits`：`*jcode-commits*`，显示会话工作
  目录的本地 `git log`；commit hash 可 `RET` 或 `M-w` 复制。

默认在打开或切换会话时自动弹出 overview（配置项
`jcode-emacs-auto-info-windows`，默认 `'(overview)`）：

```elisp
;; 同时自动弹出 overview 和 memory：
(setq jcode-emacs-auto-info-windows '(overview memory))
;; 关闭所有自动弹窗：
(setq jcode-emacs-auto-info-windows nil)
```

自动弹窗不会抢焦点（焦点仍留在 input buffer，可立即输入），已有窗口会
复用、不重复分裂，frame 过小时降级为一条 message 而不报错。自动弹窗只在
打开/切换会话时触发一次；之后刷新 header、`tool_done`、`g` 刷新或再次
`jcode-emacs-sessions-show` 同一会话都不会重复弹出或重新打开你用 `q`
关掉的窗口（直到下次打开/切换会话）。`C-c j L` 恢复布局时，仍存在且属于
当前会话的已配置信息窗 buffer 也会一并重新显示，同样不抢焦点。

## Working directory

`M-x jcode-emacs` resolves the working directory **before** it starts the
bridge and passes that value to the session-creation callback. Switching
buffers while the `hello` handshake is still in flight therefore cannot
change the directory of the new session.

- By default the directory is the `default-directory` of the buffer from
  which you invoked `M-x jcode-emacs`.
- Set `jcode-emacs-working-directory` to a directory to use it instead,
  regardless of the current buffer.
- By default `M-x jcode-emacs` asks with `read-directory-name` first.
  The prompt is prefilled with the current buffer's directory, so
  pressing `RET` accepts it:

  ```text
  M-x jcode-emacs
  Working directory: ~/proj/ RET
  ```

  Set `jcode-emacs-prompt-working-directory` to nil to skip the prompt
  and always use the buffer directory:

  ```elisp
  (setq jcode-emacs-prompt-working-directory nil)
  ```

  `C-u M-x jcode-emacs` asks once even when the option is nil.
- Non-interactive calls (batch, direct Lisp calls) never prompt.
- Paths are normalized with `expand-file-name` and
  `file-name-as-directory`, so `create_session` always receives an
  absolute directory with a trailing slash.
- A missing path, or a path that names a file instead of a directory,
  signals a readable `user-error` before any connection is started.

Run `M-x customize-group RET jcode-emacs` to see both working-directory
options together with the rest of the client settings.

The resolved directory is recorded on the connection and becomes the
session's `working_dir`; it is shown in the input buffer header line
(`◆ provider/model (effort) · working_dir`, and never in
the transcript header), in the session-picker candidates, in the
overview, and in the commits window (`git log`'s `default-directory`).
If an attached session's recorded directory no longer exists on disk,
the session is still opened and its input header line shows the
directory with a warning suffix (`目录不存在`) instead of silently
falling back to the current buffer's directory.  Invoking `M-x jcode-emacs`
again while a live ready connection exists compares the requested
directory with the connection's recorded directory: the same directory
just reports the connection status, while a different directory starts a
new session in that directory instead of silently reusing the old one;
the single-session model closes the previous session.  The connection record is updated when
the session is created, so repeated `M-x jcode-emacs` calls in that
directory do not create duplicate sessions.  `M-x
jcode-emacs-new-session` uses the same default directory rules and still
accepts a `C-u` prompt.

`C-c j d` (`M-x jcode-emacs-set-working-directory`) prompts with
`read-directory-name` defaulting to the current session's directory
(`mustmatch` non-nil) and creates a new session with that absolute
`working_dir`; choosing the same directory only reports that it is
already active.  The harness API has no "change working_dir" request,
so switching directories always means a new daemon session (the old
local session is closed per ADR-0008).

## Configuration

| Variable | Default | Meaning |
| --- | --- | --- |
| `jcode-emacs-jcode-command` | `"jcode"` | `jcode` executable (`--stdio` mode only) |
| `jcode-emacs-transport` | `'stdio` | `'stdio` subprocess or `'socket` Unix socket |
| `jcode-emacs-prefix` | `"C-c j"` | Buffer-local command prefix (nil skips binding) |
| `jcode-emacs-stream-flush-interval` | `0.05` | Coalescing interval for streaming events |
| `jcode-emacs-tool-output-limit` | `8192` | Oversized tool-output tail threshold (the whole output still folds by default) |
| `jcode-emacs-tool-preview-lines` | `12` | Max changed lines shown in an edit tool's inline diff preview (TUI parity; longer diffs show first/last halves) |
| `jcode-emacs-fold-hint` | `t` | Show the `（TAB 展开）` suffix on folded tool-card headers |
| `jcode-emacs-use-posframe` | `nil` | Show info windows in a posframe child frame (`auto` uses it when available; falls back without posframe or in terminal Emacs) |
| `jcode-emacs-auto-info-windows` | `'(overview)` | Info windows to pop up on session open/switch (`overview`, `memory`, `commits`; nil disables) |
| `jcode-emacs-follow-output` | `t` | Auto-follow new output in transcript windows that are at the bottom |
| `jcode-emacs-working-directory` | `nil` | Working directory for new sessions (nil = invocation buffer's `default-directory`) |
| `jcode-emacs-prompt-working-directory` | `t` | Prompt for the working directory on interactive startup; nil uses the buffer directory (also `C-u M-x jcode-emacs`) |
| `jcode-emacs-reconnect-max-attempts` | `5` | Max reconnect attempts after disconnect |
| `jcode-emacs-reconnect-initial-delay` | `0.1` | Initial backoff delay in seconds |
| `jcode-emacs-reconnect-max-delay` | `5.0` | Backoff cap in seconds |
| `jcode-emacs-reconnect-backoff-factor` | `2.0` | Backoff multiplier |
| `jcode-emacs-archive-on-kill` | `nil` | Archive sessions created by `create_session` on `kill-buffer` |
| `jcode-emacs-input-window-height` | `0.2` | Input window height: fraction of window height or integer lines (min `window-min-height`) |
| `jcode-emacs-side-window-side` | `'right` | Side used by the side window (`right` or `left`) |
| `jcode-emacs-side-window-width` | `36` | Side-window width in columns (adjustable with `C-c j +`; treemacs files open in popup windows, not the main window) |

Socket path resolution order: `JCODE_API_SOCKET` → `JCODE_RUNTIME_DIR` →
`XDG_RUNTIME_DIR` → `TMPDIR` → `temporary-file-directory`
(`jcode-api.sock`). Pure socket mode does not require the `jcode` binary.
A failed socket connect leaves the connection `disconnected` with a
readable error instead of hanging in `connecting`.

## Input command mode

The input buffer recognizes local slash commands (the bridge does not
interpret `/xxx` prompts).  `TAB` / `C-M-i` runs completion-at-point;
candidates carry their descriptions, prefixes complete normally, and
typos such as `/comapct` still offer `/compact`.

| Command | Description |
| --- | --- |
| `/help` | Show the slash-command index (`*jcode-slash-help*`) |
| `/clear` `/compact` | Clear the conversation / compact context |
| `/model [id]` `/models` | Choose or set a model / show routes |
| `/resume` `/sessions` `/fork` `/rename <title>` `/new [dir]` | Session management |
| `/todos` `/overview` `/memory` `/commits` | Panels and info windows |
| `/side` `/focus` | Toggle the side window / focus the input window |
| `/cancel` `/interrupt <text>` | Cancel the turn / send a soft interrupt |
| `/quit` | Close the current transcript window |

Pressing `RET` on a complete registered command executes it locally,
clears the input, and sends no prompt frame.  Arguments are parsed for
`/model`, `/rename`, `/new` and `/interrupt`.  An unregistered slash
token that shares a command prefix (for example `/foobar`) is still sent
as ordinary text; gibberish with no matching command prefix (for example
`/zzzz`) shows a did-you-mean hint and stays in the input buffer.

## Colors and icons

All status markers are plain text glyphs carried by semantic faces; no
image or emoji-font dependency is required.  The faces inherit standard
Emacs faces (`success`, `warning`, `error`, `shadow`, `link`,
`diff-added`, `diff-removed`, `font-lock-*`) so light/dark themes and
terminal frames adapt automatically.

| Semantic | Glyph | Face | TUI source |
| --- | --- | --- | --- |
| running / in-progress | `●` | `jcode-emacs-running-face` | `asap_color()` |
| done / success | `✓` | `jcode-emacs-success-face` | `success_color()` |
| failed | `✗` | `jcode-emacs-error-icon-face` | `error_color()` |
| warning / attention | — | `jcode-emacs-warning-face` | `warning_color()` |
| pending / cancelled | `○` | `jcode-emacs-pending-face` | `pending_color()` |
| timeout / waiting | `◷` | `jcode-emacs-timeout-face` | `todo_warning_color()` |
| idle / placeholder | `·` | `jcode-emacs-idle-face` | `dim_color()` |
| user prefix | `› ` | `jcode-emacs-user-prefix-face` | `user_color()` |
| output / border | `│ `, `├─` | `jcode-emacs-border-face` | `border_color()` |
| commit timeline | `● ` | `jcode-emacs-commit-face` | commit colors |
| tool name | — | `jcode-emacs-tool-name-face` | `tool_color()` |
| diff add / del | `+N` / `−N` | `jcode-emacs-diff-add-face` / `jcode-emacs-diff-del-face` | `diff_add_color()` / `diff_del_color()` |
| header icon / name / session | `◆` | `jcode-emacs-header-icon-face` / `-name-face` / `-session-face` | `header_icon_color()` / `header_name_color()` / `header_session_color()` (input header model segment) |

Tool output lines are prefixed with a dim `│ ` (each prefix keeps
`jcode-emacs-border-face`, only the line body uses `jcode-emacs-tool-face`);
tool-card headers show the status glyph, tool name, input summary and
`+N −M` diff counts plus line/byte stats.  Completed output is folded by
default; streamed/running output stays visible.  Cards never render
literal `input:` / `output:` labels: the input is only the header
summary and the output body is the `│ `-prefixed lines.  History
`role="tool"` rows are rebuilt as the same foldable cards (registered
under `tool.id`, or `history-<index>` when the id is missing) and are
folded by default.  Edit tools (`apply_patch`, `patch`, `edit`,
`multiedit`, `write`, `replace`) also render an inline diff preview
from their input (`patch_text`, `old_string`/`new_string`, `content`,
`edits`): up to `jcode-emacs-tool-preview-lines` (default 12) changed
lines with the `│ ` prefix and `diff-added`/`diff-removed` faces;
longer diffs keep the first and last halves and insert
`… N 行已隐藏` in between.  The preview stays visible while the output
region is folded; non-edit tools (for example `bash`) show only the
header summary.  Reasoning shows
`▸ 思考过程 · N 行` while folded and `▾ 思考过程` when expanded, and `C-c j
E` / `C-c j X` apply to both reasoning and tool-output folds.  Todo
checkboxes changed from the previous
`[x]/[ ]/[-]/[~]` markers to `[✓]/[○]` (and `[●]` for in-progress),
so keyboard macros or regexps that matched the old markers should be
updated.  Working-directory paths use `jcode-emacs-link-face`.

## Lifecycle

- One Emacs = one session = one connection = one transcript + one input
  buffer (ADR-0008). `M-x jcode-emacs` (new session, different directory),
  `C-c j n`, the session picker (`C-c j s`), fork/transfer, and `/new`
  close the current session before entering the new one: detach, stop
  its bridge, cancel flush/spinner/reconnect timers, kill the old
  transcript and input buffers, and unregister it. The session picker is
  therefore a switcher: choosing an existing session replaces the
  current one.
- `M-x jcode-emacs` with the same directory as the current session only
  reports connection status; a different directory replaces the session
  instead of silently reusing or duplicating it.
- The active session connection is also the global
  `jcode-emacs--connection` (or tracked in the session registry), so one
  Emacs never keeps a stale bootstrap bridge beside the session bridge.
- Disconnects retry with bounded exponential backoff; the current
  attempt count is shown in the connection status string.
- Killing either the transcript buffer or the input buffer sends
  `detach_session`, stops the bridge process (or closes the socket),
  cancels flush/spinner/reconnect timers, closes the paired buffer, and
  removes the session from the registry. It archives the daemon session
  only when `jcode-emacs-archive-on-kill` is non-nil **and** the session
  was created by this client via a successful `create_session`
  (`created-by-client` is never set by `attach_session`, so attaching an
  existing session can never archive it on kill).
- Emacs exit (`kill-emacs-hook`) stops **all** active connections —
  global and per-session — after silencing their status callbacks, so no
  `api-bridge` process is left behind and no `disconnected` noise is
  printed during batch/exit.

## Known gaps

- Harness API v1 does not expose interactive permission prompts; tool
  execution is **unattended**. `jcode-emacs` provides no "approve" UI
  (ADR-0006).
- Workspace/tab layout from `jcode-tui` is not implemented; use native
  Emacs windows with the single active jcode session (ADR-0008).
- `applet_state` is currently ignored (not rendered) in v1; only todo/side-panel snapshots and command/panel state are shown.
- Tested on GNU Emacs 30.2; Emacs 27.1 compatibility is static only in
  this environment.
- `soft_interrupt_ids` capability gating for queued previews is not yet
  implemented; previews also reconcile from `session_status`.
- The `python3`-based fake bridge is used by some ERT tests; those cases
  skip themselves when `python3` is unavailable.
