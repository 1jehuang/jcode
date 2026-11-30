# `/restart` and `/update`

Claude commands: /restart /update
Parity: collision

Claude restarts and resumes the session to apply an installed update. `/update` is an alias. The documented command requires 2.1.288, a Pro/Max/Ultra plan, and native macOS or Linux installation, excluding WSL.

Jcode's [restart branch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/tui_lifecycle_runtime.rs:773) explicitly restarts the same binary. It saves provider session identity, reload status, and draft input. `/reload` instead checks for a newer binary and sets a reload request. `/update` uses its own update-channel parser and installation workflow. These operations are intentionally separate.

Parity is a **collision**. Preserve Jcode's three operations and explain their difference in migration help. If a unified restart-after-update action is added, name the binary/channel it will activate and validate session recovery before exiting.

Acceptance should distinguish same-binary restart, newer-binary reload, absent update, failed update, and recovery after relaunch. Verify the daemon serving requests as well as client version. Use an isolated socket and disposable install tree, not the shared running agent.

Confidence is high for source-visible branching. Installed 2.1.332 findings identify a local restart registration alias `update`, gate `Kmo`, noninteractive false, loader `chunk-zwjksx7b.js`. The gate outcome was not executed. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [artifact inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/01-claude-code-inventory.md), [2.1.288 changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21288).
