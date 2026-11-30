# /goal
Claude commands: /goal
Parity: Disabled command with planning building blocks

Audit date: 2026-11-30. Jcode source baseline: 005fcbb160. Classification: **Disabled command with related planning building blocks**.

## Claude contract and gates

One active completion condition per session, max 4000 characters. Setting replaces prior condition and starts a turn. No args shows current/last achieved. clear/stop/off/reset/none/cancel clears. Evaluator uses configured small model and transcript after turns, with met/not-yet/impossible verdicts. Active goal restores on resume with counters reset. Background work defers evaluation. Unrecoverable auth/credits/context/model errors clear, transient errors retry then pause. Permissions remain unchanged. Installed interactive command immediate, headless supportsNonInteractive and post-text dispatch.

The prose contract above is the current official documentation contract unless explicitly identified as installed evidence. Current docs are not proof that the installed account enables the command. See [shared evidence and limits](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md).

## Installed 2.1.332 evidence

The main command-object inventory does not establish this registration. Other embedded chunks and bundled resources are relevant. Absence from that inventory is not absence from the installed product.

The artifact agent's [registry](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry.json) and [dispatch excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) independently show that bundled factories become prompt commands, policy is checked before isEnabled, and menu visibility is a separate filter. Static declaration presence establishes packaged code, not account eligibility or a successful service call. Minified predicates remain unresolved unless the shared evidence map gives a resolved condition. No feature was enabled and no remote workflow was launched for this audit.

Absolute byte 336341575 contains both immediate interactive and local noninteractive declarations. Noninteractive has supportsNonInteractive:true and thinClientDispatch:"post-text", enabled by ge() || Fn(). The detailed evaluation/error/resume behavior is sourced from current goal documentation, not inferred from these declarations.

## Jcode implementation and bounded comparison

- [crates/jcode-tui/src/tui/app/commands.rs:2446](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:2446): Explicit disabled /goal and /mission handler.
- [crates/jcode-app-core/src/tool/goal.rs:108](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/goal.rs:108): Actual tool is initiative with create/update/checkpoint actions.
- [crates/jcode-tui/src/tui/app/commands.rs:2341](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:2341): Initiative overview/resume UI.

The comparison checks both command dispatch in `crates/jcode-tui/src/tui/app/commands.rs` and `commands_dispatch.rs`, and the relevant tool/registry bodies above. A bounded exact-name search covered `crates/jcode-tui/src/tui/app`, `crates/jcode-base/src/skill.rs` and `crates/jcode-app-core/src/tool` for the assigned bundled command names. It found no direct handlers for the artifact, design, research, shipping or insight command names. This does not exclude user-installed skills, plugins, generic shell/MCP composition or functionality outside those paths. /mobile and disabled /goal are explicit exceptions. A matching personal skill is not a built-in distribution guarantee.

## Import recommendation

Implement a distinct session completion evaluator rather than alias durable initiatives. Persist condition/verdict, expose spend/turn count, pause on no progress and preserve permission gates.

## Acceptance scenarios

- Not-yet starts one follow-up.
- Met clears once.
- Impossible records reason.
- Resume resets counters.
- Background task completion cannot cause duplicate turns.
- Clear stops continuation.

## Unknowns and evidence boundary

Account/server feature flags, organization policies, OAuth grants, hosted template availability, billing and successful cloud-side execution were not exercised. The recommended behavior is a proposed Jcode design, not an observed implementation. For documentation details beyond the command table, follow the feature page linked there. Installed handler tracing and artifact inventory reconciliation are recorded separately in the shared map.

Sources: [official command reference](https://code.claude.com/docs/en/commands.md), [skills](https://code.claude.com/docs/en/skills.md), [artifacts](https://code.claude.com/docs/en/artifacts.md), [workflows](https://code.claude.com/docs/en/workflows.md), [ship/steward](https://code.claude.com/docs/en/ship-command.md), [goal](https://code.claude.com/docs/en/goal.md).
