# `/debug`

Claude commands: /debug
Parity: partial

Claude's current `/debug [description]` is a bundled skill that turns on session debug logging and investigates runtime issues through the log. Logging starts at invocation if it was not enabled at launch. Optional text focuses the diagnosis. Historical native diagnostics and a prompt-driven investigation should be distinguished.

Jcode has [debug command machinery](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/debug.rs) and [debug command execution](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/debug_cmds.rs), with developer diagnostics rather than an established matching user-facing `/debug <problem>` investigation contract. The shared dispatcher invokes debug handling, but that does not prove the same prompt, logging scope, or repair flow.

Parity is partial under different command forms. Add a user-oriented diagnostic action that explicitly enables bounded logging, records the start point, gathers redacted evidence, and hands an issue description plus relevant logs to the model. Keep developer fixture commands separate from ordinary troubleshooting.

Acceptance should start logging on demand, reproduce a fixture failure, inspect only the scoped log, redact secrets, and restore the prior logging preference when advertised. Diagnostics must remain useful offline and must not silently repair settings. No debug configuration was changed here.

Confidence is high for the documented skill semantics, medium for the breadth of Jcode debug controls because every developer branch was not traced. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [bundled skills](https://code.claude.com/docs/en/skills#bundled-skills), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
