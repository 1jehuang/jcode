# `/skills` and custom skill commands

Claude commands: /skills
Parity: Partial execution compatibility

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) describes a filterable list, token sorting with `t`, and visibility cycling with Space or Enter. Plugin skills, `disable-model-invocation: true` skills, and managed or `--settings` overrides cannot be cycled. The [skills guide](https://code.claude.com/docs/en/skills) retains `.claude/commands/` compatibility, supports argument substitution, subagent execution, and inline shell expansion before the model receives the prompt. The [2.1.332 changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332) adds MCP server skills under `server:skill`.

## Jcode equivalent and handler

[`handle_info_command`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui.rs:1722) opens the skills dialog. [`input.rs`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:3773) resolves a skill, refreshes on a miss, checks its override, then loads prompt text. A bare skill invocation can activate it without starting a model turn. [`Skill::invocation_text`](/Users/siavash/Projects/jcode/crates/jcode-base/src/skill.rs:1349) expands `$ARGUMENTS`, skill directory, and plugin root. [`tool/skill.rs`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs:191) provides the tool-loading path. These paths must be compared separately.

## Parity classification

Substantial prompt-loading overlap, incomplete execution-contract compatibility. Reading Markdown does not establish Claude inline-shell, `context: fork`, model override, or tool-policy enforcement.

## Import recommendation

Publish a supported-frontmatter matrix and diagnose unsupported execution fields before loading. Unify slash and tool argument delivery. Treat inline shell as an explicit execution feature with a gate, not text substitution.

## Acceptance scenarios

Import a custom command and skill with arguments, a namespaced collision, inline shell, `context: fork`, and tool restrictions. Verify actual behavior for both slash and tool invocation. A bare invocation, disabled skill, and MCP-provided skill each need distinct expected outcomes.

## Confidence, unknowns, and evidence

High for Jcode's inspected prompt paths. Current source proves substitutions, not complete Claude execution compatibility. No skill shell commands ran.
