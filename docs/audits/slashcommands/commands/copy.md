# `/copy`

Claude commands: /copy
Parity: missing

Claude's `/copy [N]` copies the Nth-latest assistant reply, defaulting to the latest. A response with code blocks or blockquotes opens a block/full-response picker. Pressing `w` writes the selection to a file, which helps over SSH. Clipboard permissions and terminal integration can affect the operation.

Jcode has transcript inspection through [the `/transcript` handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1505), but no built-in `/copy` parser in the examined registry and shared dispatcher. Existing selection/clipboard keyboard behavior does not establish ordinal assistant-reply selection or block extraction.

Parity is **missing** for the slash command. Implement response selection over the rendered assistant message model, add `N` validation, and share a plain-text/block renderer with export. Supply a file fallback when the terminal cannot write to the clipboard. Do not count tool messages as assistant responses accidentally.

Acceptance should copy the latest and second-latest replies, select fenced code and a blockquote, reject zero/out-of-range values, and handle an empty session. Test unavailable clipboard access, SSH, Unicode, and multiple blocks. A file fallback must use safe destination creation and report the actual path.

Confidence is high for the documented contract and bounded command gap. Clipboard behavior was deliberately not probed. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [terminal setup](https://code.claude.com/docs/en/terminal-config#enable-option-key-shortcuts-on-macos), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
