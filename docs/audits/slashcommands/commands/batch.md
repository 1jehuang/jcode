# /batch
Claude commands: /batch
Parity: Partial building blocks, name collision

Audit date: 2026-11-30. Jcode source baseline: 005fcbb160. Classification: **Partial building blocks, name collision**.

## Claude contract and gates

Research and propose 5 to 30 independent work units. After plan approval run a background agent per isolated worktree, test, then open PR or report result. Git repository or WorktreeCreate hook required, non-git support v2.1.281+. Installed registration disables model invocation and requires user invocation.

The prose contract above is the current official documentation contract unless explicitly identified as installed evidence. Current docs are not proof that the installed account enables the command. See [shared evidence and limits](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md).

## Installed 2.1.332 evidence

The main command-object inventory does not establish this registration. Other embedded chunks and bundled resources are relevant. Absence from that inventory is not absence from the installed product.

The artifact agent's [registry](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry.json) and [dispatch excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) independently show that bundled factories become prompt commands, policy is checked before isEnabled, and menu visibility is a separate filter. Static declaration presence establishes packaged code, not account eligibility or a successful service call. Minified predicates remain unresolved unless the shared evidence map gives a resolved condition. No feature was enabled and no remote workflow was launched for this audit.

Absolute byte 326218502 registers name:"batch" through Ac, with userInvocable:true and disableModelInvocation:true. Its prompt includes code review, fixing surfaced findings and running project tests before reporting unit results. Worktree-agent orchestration is distinct from the Jcode BatchTool body.

## Jcode implementation and bounded comparison

- [crates/jcode-app-core/src/tool/batch.rs:197](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/batch.rs:197): Concurrent tool executor rejects nested batch and ask_user.
- [crates/jcode-app-core/src/server/swarm_persistence.rs:679](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/swarm_persistence.rs:679): Swarm persistence.
- [crates/jcode-app-core/src/tool/skill.rs:131](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs:131): Prompt workflow loading.

The comparison checks both command dispatch in `crates/jcode-tui/src/tui/app/commands.rs` and `commands_dispatch.rs`, and the relevant tool/registry bodies above. A bounded exact-name search covered `crates/jcode-tui/src/tui/app`, `crates/jcode-base/src/skill.rs` and `crates/jcode-app-core/src/tool` for the assigned bundled command names. It found no direct handlers for the artifact, design, research, shipping or insight command names. This does not exclude user-installed skills, plugins, generic shell/MCP composition or functionality outside those paths. /mobile and disabled /goal are explicit exceptions. A matching personal skill is not a built-in distribution guarantee.

## Import recommendation

Create a separately named migration workflow over swarm lanes. Keep the batch tool as concurrent tool dispatch. Offer worktrees when units require isolation.

## Acceptance scenarios

- No workers before plan acceptance.
- Two workers cannot overwrite the same file.
- A failing unit reports failure without hiding successful units.

## Unknowns and evidence boundary

Account/server feature flags, organization policies, OAuth grants, hosted template availability, billing and successful cloud-side execution were not exercised. The recommended behavior is a proposed Jcode design, not an observed implementation. For documentation details beyond the command table, follow the feature page linked there. Installed handler tracing and artifact inventory reconciliation are recorded separately in the shared map.

Sources: [official command reference](https://code.claude.com/docs/en/commands.md), [skills](https://code.claude.com/docs/en/skills.md), [artifacts](https://code.claude.com/docs/en/artifacts.md), [workflows](https://code.claude.com/docs/en/workflows.md), [ship/steward](https://code.claude.com/docs/en/ship-command.md), [goal](https://code.claude.com/docs/en/goal.md).
