# `/autocompact`

Claude commands: /autocompact
Parity: missing

Claude documents `/autocompact [auto|<tokens>]` from 2.1.221 onward. It controls how full the context becomes before automatic compaction. An explicit size such as `500k` is saved to user settings and applied to the session. `auto` restores the model-tuned window. Bare invocation opens a dialog. Model capacity and other overrides constrain the effective value.

Jcode exposes [compaction modes](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:3238) and reports the compaction manager's budget through [context diagnostics](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui.rs:1956). Changing reactive/proactive/semantic policy is not the same as changing a token threshold. The examined built-in registry and shared dispatcher contain no `/autocompact` handler.

Parity is **missing** for the command contract. Add a threshold setting with `auto`, validated numeric suffixes, requested/effective values, and explicit session versus saved-default scope. Recompute on model switches. Preserve a provider-managed context policy instead of pretending that a local threshold controls every backend.

Acceptance should cover `auto`, `500k`, malformed values, zero, a threshold beyond the active model's capacity, model changes, and providers that do not expose Jcode-managed compaction. Restart should recover only values explicitly saved. Failed persistence must leave a truthful message about the active session value.

Confidence is high for the documented contract and bounded command absence. Effective threshold behavior needs runtime validation in an isolated daemon. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [auto-compact window and overrides](https://code.claude.com/docs/en/model-config#set-the-auto-compact-window), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21221).
