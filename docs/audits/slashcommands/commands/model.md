# `/model`

Claude commands: /model
Parity: partial

Claude's current `/model [model]` switches the model and normally saves the default for new sessions. Bare invocation opens a picker whose `s` action makes a session-only switch. Supported models expose effort controls there. The documented `-p` form requires an argument and does not save the default. Availability depends on provider, policy, and account, not merely a built-in alias list. The 2.1.332 changelog changes several cloud-provider aliases and fallback rules.

Jcode's [model handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/model_context_commands.rs:50) accepts `/model`, `/models`, and explicit model text. It calls the provider's `set_model`, then [finalize_model_switch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/model_context.rs:49). Finalization invalidates picker caches, updates context limits and account routing, clears the provider conversation ID, and persists the active model in the session. This path does not establish a saved default for future unrelated sessions. A separate catalog refresh branch publishes progress and asynchronous refresh completion.

Parity is **partial**. Add explicit session/default scope to the picker and command grammar if Claude-style persistence is wanted. Reuse discovery and provider validation. Do not import static Claude model lists as Jcode allowlists, or assume that a saved credential grants every model.

Acceptance should switch to a discovered future model, reject an unavailable one, preserve prior state after failure, save session routing, and verify the model used by the next actual request. A session-only switch must not change a new session's default. Test model changes during work and remote publication separately.

Confidence is high for the cited state changes and documented scope, not runtime provider acceptance. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [model configuration](https://code.claude.com/docs/en/model-config#setting-your-model), [2.1.332 alias/fallback changes](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332).
