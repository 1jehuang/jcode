# `/effort`

Claude commands: /effort
Parity: partial

Claude documents reasoning levels from `low` through `xhigh`, `max`, and `auto`, plus `status`. `max` is session-only. `/effort ultracode [on|off]` controls a separate workflow policy whose key persists. Explicit on/off requires 2.1.284 or later. Supported levels and when a queued change takes effect depend on the selected model and runtime.

Jcode's [effort handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/model_context_commands.rs:87) prints the current and available provider efforts on bare invocation. With an argument it delegates directly to `set_reasoning_effort`. Successful changes can also change the model, update session model metadata, invalidate picker/header caches, and refresh the effort indicator. The parser has no dedicated `status`, `auto`, or `ultracode` branch. A provider accepting a word is not evidence that it implements Claude's scope or workflow semantics.

Parity is **partial**. Add `/effort status` as a query alias and map `auto` only where a provider supports reset-to-default. Keep workflow automation out of the reasoning-level parser unless implemented explicitly. Display supported levels and persistence scope per provider.

Acceptance should exercise supported/unsupported providers, invalid values, `status` without a mutation, reset-to-default, a model whose effort change changes its model ID, and a mid-turn change. Verify the actual next request rather than only the status bar. Save/restart behavior must match the advertised scope.

Confidence is high for handler delegation, medium for provider-specific accepted vocabulary. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [effort levels](https://code.claude.com/docs/en/model-config#adjust-effort-level), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21284).
