# /workflows
Claude commands: /workflows
Parity: Partial building blocks, runtime gap

Audit date: 2026-11-30. Jcode source baseline: 005fcbb160. Classification: **Partial building blocks, runtime gap**.

## Claude contract and gates

Background JavaScript orchestration runtime with script variables and repeatable control flow. Progress view lists running/completed runs, one run opens directly. p pauses/resumes, x stops agent/run, r restarts selected agent, s saves reusable command, arrows/Enter drill down. Installed immediate local-jsx gate iy(), thinClientDispatch control-request.

The prose contract above is the current official documentation contract unless explicitly identified as installed evidence. Current docs are not proof that the installed account enables the command. See [shared evidence and limits](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md).

## Installed 2.1.332 evidence

The main command-object inventory does not establish this registration. Other embedded chunks and bundled resources are relevant. Absence from that inventory is not absence from the installed product.

The artifact agent's [registry](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry.json) and [dispatch excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) independently show that bundled factories become prompt commands, policy is checked before isEnabled, and menu visibility is a separate filter. Static declaration presence establishes packaged code, not account eligibility or a successful service call. Minified predicates remain unresolved unless the shared evidence map gives a resolved condition. No feature was enabled and no remote workflow was launched for this audit.

Absolute byte 336348701 contains the local-jsx controller. iy at 310291068 resolves Ota, checking supported runtime, disableWorkflows source, allow_workflows, host availability and enableWorkflows. This confirms a controller gate beyond the command table, while pause/replay semantics still rely on the documented runtime contract.

## Jcode implementation and bounded comparison

- [crates/jcode-app-core/src/server/swarm_persistence.rs:510](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/swarm_persistence.rs:510): Restores persisted runtime state.
- [crates/jcode-app-core/src/server/swarm_persistence.rs:679](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/swarm_persistence.rs:679): Writes swarm state.
- [crates/jcode-app-core/src/tool/skill.rs:131](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs:131): Skills are prompt loading, not script runtime.

The comparison checks both command dispatch in `crates/jcode-tui/src/tui/app/commands.rs` and `commands_dispatch.rs`, and the relevant tool/registry bodies above. A bounded exact-name search covered `crates/jcode-tui/src/tui/app`, `crates/jcode-base/src/skill.rs` and `crates/jcode-app-core/src/tool` for the assigned bundled command names. It found no direct handlers for the artifact, design, research, shipping or insight command names. This does not exclude user-installed skills, plugins, generic shell/MCP composition or functionality outside those paths. /mobile and disabled /goal are explicit exceptions. A matching personal skill is not a built-in distribution guarantee.

## Import recommendation

Keep swarm task orchestration, then add a versioned workflow script runtime only with durable checkpoints, bounded resources and replay semantics. Saving a prompt alone is insufficient.

## Acceptance scenarios

- Pause prevents new agent dispatch.
- Resume avoids duplicate completed work.
- Saving/reloading preserves script version.
- Restarting one failed agent leaves unrelated results intact.

## Unknowns and evidence boundary

Account/server feature flags, organization policies, OAuth grants, hosted template availability, billing and successful cloud-side execution were not exercised. The recommended behavior is a proposed Jcode design, not an observed implementation. For documentation details beyond the command table, follow the feature page linked there. Installed handler tracing and artifact inventory reconciliation are recorded separately in the shared map.

Sources: [official command reference](https://code.claude.com/docs/en/commands.md), [skills](https://code.claude.com/docs/en/skills.md), [artifacts](https://code.claude.com/docs/en/artifacts.md), [workflows](https://code.claude.com/docs/en/workflows.md), [ship/steward](https://code.claude.com/docs/en/ship-command.md), [goal](https://code.claude.com/docs/en/goal.md).
