# `/vim`, removed command

Claude commands: /vim
Parity: removed, platform-specific

The current official reference explicitly says `/vim` was removed in Claude Code 2.1.92. Vim/Normal editing is now selected through `/config` under Editor mode. The interactive guide documents motions, visual mode, and insert-mode sequence remaps. The catalog retains a row for this removed command, so counting catalog rows is not counting live commands.

The installed 2.1.332 artifact retains a compatibility stub. The [constructor-and-stubs excerpt](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json:28), original binary offset 319483480, defines `Oro("vim","Editor mode")` with description `Editor mode moved to /config`, hidden state true, and gate `Z7e()`. This reconciles the apparent conflict: packaged name presence does not mean the old toggle remains available. The gate was not executed.

Jcode's examined [built-in registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs:1) and [shared dispatch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:229) do not establish a `/vim` toggle. General configurable keybindings are not evidence of Vim modal editing parity.

Classification is **missing editing capability, removed Claude command**. If modal editing is wanted, implement an editor-mode setting with explicit state transitions and documented supported motions. A compatibility `/vim` hint can point to that setting, but importing a removed name alone has little value.

Acceptance should test Insert/Normal transitions, multiline motions, visual selections, undo, paste, and Esc behavior around rewind. The mode must not accidentally submit or discard a draft. This audit did not exercise either editor at runtime.

Confidence is high for the documented removal and bounded command absence, lower for the total editor-capability comparison. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [Vim editing](https://code.claude.com/docs/en/interactive-mode#vim-editor-mode), [2.1.92 changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#2192).
