# /autofix-pr
Claude commands: /autofix-pr
Parity: Partial building blocks, cloud service gap

Audit date: 2026-11-30. Jcode source baseline: 005fcbb160. Classification: **Partial building blocks, cloud service gap**.

## Claude contract and gates

Cloud session watches the checked-out branch PR and pushes fixes for CI and review comments. Uses gh pr view, optional prompt replaces default broad fix instructions. Requires gh and cloud access. Installed gate fro() && !ge(), availability claude-ai/console-profile, policyGate m5.

The prose contract above is the current official documentation contract unless explicitly identified as installed evidence. Current docs are not proof that the installed account enables the command. See [shared evidence and limits](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md).

## Installed 2.1.332 evidence

At extracted source offset 3270645: `{type:"local-jsx",name:"autofix-pr",description:"Monitor and autofix any issues with the current PR",argumentHint:void 0,availability:["claude-ai","console-profile"],isEnabled:()=>fro()&&!ge(),policyGate:m5,get isHidden(){return!fro()},userFacingName(){return"autofix-pr"}}`

The artifact agent's [registry](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry.json) and [dispatch excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) independently show that bundled factories become prompt commands, policy is checked before isEnabled, and menu visibility is a separate filter. Static declaration presence establishes packaged code, not account eligibility or a successful service call. Minified predicates remain unresolved unless the shared evidence map gives a resolved condition. No feature was enabled and no remote workflow was launched for this audit.

## Jcode implementation and bounded comparison

- [crates/jcode-tui/src/tui/app/commands_review.rs:560](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:560): One-shot reviewer inspects focused diff and reports correctness findings.
- [crates/jcode-tui/src/tui/app/commands_review.rs:973](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:973): Local review dispatch.
- [crates/jcode-app-core/src/server/swarm_persistence.rs:679](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/swarm_persistence.rs:679): Swarm state persistence supports durable coordination.

The comparison checks both command dispatch in `crates/jcode-tui/src/tui/app/commands.rs` and `commands_dispatch.rs`, and the relevant tool/registry bodies above. A bounded exact-name search covered `crates/jcode-tui/src/tui/app`, `crates/jcode-base/src/skill.rs` and `crates/jcode-app-core/src/tool` for the assigned bundled command names. It found no direct handlers for the artifact, design, research, shipping or insight command names. This does not exclude user-installed skills, plugins, generic shell/MCP composition or functionality outside those paths. /mobile and disabled /goal are explicit exceptions. A matching personal skill is not a built-in distribution guarantee.

## Import recommendation

Add an explicit PR-watch task with an exact repository/branch/PR binding, budget, stop control and durable receipts before considering cloud execution.

## Acceptance scenarios

- Detect the branch PR.
- A new head invalidates stale findings.
- CI failure triggers one scoped repair.
- Stop prevents further pushes.

## Unknowns and evidence boundary

Account/server feature flags, organization policies, OAuth grants, hosted template availability, billing and successful cloud-side execution were not exercised. The recommended behavior is a proposed Jcode design, not an observed implementation. For documentation details beyond the command table, follow the feature page linked there. Installed handler tracing and artifact inventory reconciliation are recorded separately in the shared map.

Sources: [official command reference](https://code.claude.com/docs/en/commands.md), [skills](https://code.claude.com/docs/en/skills.md), [artifacts](https://code.claude.com/docs/en/artifacts.md), [workflows](https://code.claude.com/docs/en/workflows.md), [ship/steward](https://code.claude.com/docs/en/ship-command.md), [goal](https://code.claude.com/docs/en/goal.md).
