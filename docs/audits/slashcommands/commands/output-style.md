# `/output-style`

Claude commands: /output-style
Parity: missing

Claude's `/output-style [style]` lists or selects an output style, such as concise. The documented command requires 2.1.269 or later. Styles affect model instructions, so they differ from a UI filter that merely hides text after generation.

Installed 2.1.332 evidence complicates the public description. The [constructor-and-stubs excerpt](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json:28), original offset 319483480, contains a hidden `Output style moved to /config` stub gated by `Z7e()`. A separate local implementation remains enabled under `ge()||!Z7e()||Iro()` and loads `chunk-tyj6xj0d.js`. Thus some runtime modes can retain the command while others show a migration hint. The predicates were not executed and availability cannot be flattened to a universal yes/no.

No built-in `/output-style` handler was found in Jcode's examined [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs:1) or [dispatcher](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:229). Skills and instruction files can influence writing, but that does not establish style discovery, persistence, or precedence compatibility.

Parity is **missing**. Add named instruction profiles only with a defined precedence against system/project/user instructions and explicit persistence. Keep custom skill loading separate unless profiles deliberately use that mechanism.

Acceptance should select a built-in/custom style, clear it, reject an unknown style, resume a session, and inspect the actual request instructions. It must not silently weaken tool or project rules. No output-style setting or model request was changed here.

Confidence is high for the command gap and documented minimum version, lower for all alternative prompt customization. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [output styles](https://code.claude.com/docs/en/output-styles#change-your-output-style), [2.1.269 changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21269).
