# cowork-plugin bundled guidance

Claude commands: /cowork-plugin
Parity: Plugin authoring building blocks, hidden host guidance differs

## Claude semantics and gates

Installed [factory evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/bundled-skills.json) resolves `$Mr` to cowork-plugin at byte 314246319. Factory byte 326297401 has `userInvocable:false`, lazy SKILL_FILES/SKILL_MD, and gate `jh() || Pg() || CLAUDE_CODE_COWORK_PLUGIN_SKILL && !K2()`. Its adjacent description covers creating/customizing Cowork plugins, connectors, skills and organization setup. Optional request text is appended to the prompt.

This is a resolved bundled model-facing factory, not ordinary slash menu support. The [wrapper and menu filters](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) corroborate that distinction. Current public command table omission is separate from static presence. Module reachability and helper identities remain unresolved.

## Jcode building blocks and bounded absence

[Plugin manager](/Users/siavash/Projects/jcode/crates/jcode-base/src/plugin.rs:126) scopes installation state to user root/project directory. [Plugin manifest](/Users/siavash/Projects/jcode/crates/jcode-base/src/plugin.rs:64) and [skill loading](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs:131) provide real packaging/loading building blocks. Exact cowork-plugin search across TUI app, base skill/plugin files and app-core tools found no built-in authoring guidance. A Jcode plugin package is not automatically a Cowork plugin.

## Import recommendation and acceptance scenarios

Write a Jcode-specific plugin-authoring guide from actual manifest and tool contracts, with validated examples. Do not import Cowork host assumptions or imply schema interchangeability.

- Generated manifest loads through Jcode's plugin discovery.
- Referenced skills and MCP commands resolve without personal absolute paths.
- Model-facing guidance stays out of normal slash menus unless deliberately made user-invocable.

## Unknowns

Bundled resource body and actual Cowork host execution were not traced fully. No plugin was installed or modified.
