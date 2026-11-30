# `/tui`

Claude commands: /tui
Parity: missing

Claude's `/tui [classic|fullscreen]` selects a renderer and relaunches. Bare invocation reports the active renderer. `default` selects classic, and the explicit `classic` argument requires 2.1.327 or later. Fullscreen uses an alternate screen and exposes other commands such as focus and scroll-speed.

Jcode's [restart/reload lifecycle](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/tui_lifecycle_runtime.rs:743) preserves a session during client relaunch, but no `/tui` command or equivalent two-renderer selector was identified in the examined registry/dispatcher. A fullscreen TUI in Jcode does not establish Claude's classic/fullscreen alternatives.

Parity is **missing**. Only add a renderer selector if Jcode actually supports independently maintained rendering modes. A useful smaller import is a read-only renderer/terminal-capability status and reliable repaint recovery.

Acceptance for any selector should save draft/session state, restore terminal mode, relaunch into the selected renderer, and recover from invalid values or startup failure. Test redirected output and SSH explicitly. No renderer was relaunched here.

Confidence is high for the documented contract and command gap, limited for possible renderer options outside slash dispatch. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [fullscreen](https://code.claude.com/docs/en/fullscreen), [2.1.327 changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21327).
