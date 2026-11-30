# `/keybindings-help`

Claude commands: /keybindings-help
Parity: conditional model-facing guidance

Claude Code 2.1.332 includes a bundled prompt registration at binary byte offset `326381195`. It has `userInvocable:false`, an enablement predicate `JEe`, and `allowedTools:["Read"]`. The description targets shortcut customization, key rebinding, chords and editing `~/.claude/keybindings.json`. Its prompt builder collects reserved shortcuts, available contexts and available actions before adding any user request. See the exact registration in [bundled-skills.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/bundled-skills.json). This is model-facing guidance, not a supported ordinary `/keybindings-help` menu action. Whether the module loads and the gate passes for an account remains unverified.

Jcode's [keybindings handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:800) provides system shortcut conflict diagnostics under `/keys` and its `/keybindings` alias. Its [registered commands](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs:204) also expose config editing. A bounded search of the registry, shared dispatcher and skill input path did not establish a bundled `keybindings-help` instruction package. General skill loading can supply guidance, but does not guarantee a current roster of Jcode actions or reserved shortcuts.

Import the idea of generating binding guidance from Jcode's actual action schema and platform keymap. Keep diagnostics, editing and model-facing guidance separate. Link that guidance from the [keybindings comparison](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/keybindings.md). An internal guidance skill should not become user-invocable merely because a name appears in an extracted factory.

Acceptance should build the action/context list from the running version, identify reserved terminal shortcuts, validate a proposed chord before saving, preserve unrelated configuration, and explain platform restrictions. A removed action must disappear from the generated guidance. No bindings were edited and no model prompt was executed during this audit. Confidence is high for the retained declaration and Jcode handler, limited for end-to-end editing behavior.
