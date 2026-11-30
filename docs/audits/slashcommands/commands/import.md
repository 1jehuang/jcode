# `/import`

Claude commands: /import
Parity: Partial file compatibility

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) accepts `codex|gemini|cursor`, `--dry-run`, and `--yes`, importing instructions, MCP, commands, agents, and skills. In `-p` it previews and prints a confirmation command. Cursor requires 2.1.265. Unavailable on third-party clouds, Claude apps gateways, or with feature-flag fetching disabled. Installed declarations at 319486781 and 319486980 distinguish immediate UI and headless local paths.

## Jcode equivalent and handler

No `/import` core route in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`SkillRegistry`](/Users/siavash/Projects/jcode/crates/jcode-base/src/skill.rs:298) reads compatible `.claude/skills` and `.agents/skills` locations directly. Reading existing files is not a previewable migration of settings, MCP, and instruction formats.

## Parity classification

Partial direct-read compatibility, missing migration workflow.

## Import recommendation

Build a dry-run manifest with per-field compatibility, conflicts, exact destination files, and credential exclusions. Prefer references to shared files when duplication would diverge.

## Acceptance scenarios

Preview a fixture containing instructions, MCP credentials, and incompatible agent metadata. Dry-run must write nothing. Apply must preserve unsupported fields as reported evidence and never copy credentials into tracked files.

## Confidence, unknowns, and evidence

High for official and [installed declaration](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json), medium for full format compatibility. No import ran.
