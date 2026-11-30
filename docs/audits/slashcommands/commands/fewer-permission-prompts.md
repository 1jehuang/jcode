# `/fewer-permission-prompts`

Claude commands: /fewer-permission-prompts
Parity: Missing workflow

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) marks this as a bundled skill that examines transcripts for frequent read-only Bash and MCP calls and adds a prioritized allowlist to project `.claude/settings.json`. This is a model-driven policy-writing workflow, not a deterministic rule-list panel. Bundled-skill availability and overrides apply.

## Jcode equivalent and handler

No core entry in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). Jcode can load skills through [`tool/skill.rs`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs), but its [`safety`](/Users/siavash/Projects/jcode/crates/jcode-base/src/safety.rs) schema must govern any generated approvals.

## Parity classification

Missing bundled policy-tuning workflow.

## Import recommendation

Generate a reviewable proposal tied to actual denied read-only operations. Do not blindly copy Claude allowlist syntax into Jcode.

## Acceptance scenarios

Fixture history containing `git status`, a mutating shell command, and a misleadingly named MCP tool must produce only justified narrow rules. Show scope and test each proposed match before saving.

## Confidence, unknowns, and evidence

Medium. Official workflow classification is established. No user transcript or policy was changed.
