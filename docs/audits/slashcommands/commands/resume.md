# `/resume` and `/continue`

Claude commands: /resume /continue
Parity: partial, collision

Claude accepts a session ID or name, or opens a picker with no argument. `/continue` is an alias. Since 2.1.285, resuming a running background session attaches this terminal to it and backgrounds the current conversation. Earlier releases refused that case. A picker entry is therefore more than an inert transcript file.

Jcode's [session dispatch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1659) opens `open_session_picker` for bare `/resume`, `/sessions`, or `/session`. It does not parse an argument there. Jcode has CLI resume paths and active-session controls, but those do not establish slash-level ID/name lookup or Claude's attachment transition. [SSH dispatch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:130) blocks laptop-local session operations.

Jcode already owns `/continue` in [connected remote key handling](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/key_handling.rs:528), with aliases `/resumeall` and `/resume-all`. It asks the server to continue eligible interrupted live sessions across the live set. This is a cross-session action, not Claude's alias for selecting one historical conversation.

Parity is **partial**, with a **collision** on `/continue`. Add `/resume <id|name>` through the picker's loader. Preserve the existing continue-all operation under its explicit aliases and require a documented migration decision before changing `/continue`. Define ambiguity handling and running-session attachment before importing Claude's background behavior. Do not reinterpret a remote session ID as a laptop path.

Acceptance should resolve an exact ID, unique title, duplicate title, absent session, damaged history, and running session. Cancelling the picker must preserve the current draft and session. An SSH invocation must either use a supported wire route or explain the limitation without touching local history.

Confidence is high for the bare local parser and documented version change. Resume restoration, running-session ownership, and CLI/slash differences require isolated runtime checks. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [sessions](https://code.claude.com/docs/en/sessions#resume-a-running-background-session), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21285).
