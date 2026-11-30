# `/advisor`

Claude commands: /advisor
Parity: missing

Claude enables an advisor tool that consults a second model at selected points. It accepts a model or `off`, with a picker when interactive and a text query without an argument in noninteractive or Remote Control sessions. The current reference names model families and full IDs, and gates Fable on access. These forms require 2.1.260.

Jcode's [model command](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/model_context_commands.rs:50) changes the primary provider model. Subagent model and review controls exist separately, but no `/advisor` registration or advisor lifecycle was established in the examined registry/dispatcher. A second agent is not automatically equivalent to an advisor consulted by the primary model.

Parity is missing. Add an explicit advisor capability only if the primary request path can expose a consult tool, model routing, budget, and output handling. Reuse provider discovery rather than hardcoding Claude's models. Define how adviser advice reaches the primary context and how failures affect the main turn.

Acceptance should enable/query/disable an advisor, reject inaccessible models, capture which calls use the secondary route, and preserve the main turn on advisor failure. Verify token/cost reporting and remote controls. No secondary-model request was sent here.

Confidence is high for official semantics and bounded command absence, limited for Jcode alternatives beyond the examined handlers. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [advisor](https://code.claude.com/docs/en/advisor#choose-an-advisor-model), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21260). Installed gated availability was not executed.
