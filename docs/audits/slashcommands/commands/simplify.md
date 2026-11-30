# /simplify
Claude commands: /simplify
Parity: Partial building blocks

Audit date: 2026-11-30. Jcode source baseline: 005fcbb160. Classification: **Partial building blocks**.

## Claude contract and gates

Four parallel cleanup reviewers cover reuse, simplification, efficiency and abstraction level, then deduplicate and apply fixes. Correctness bugs are outside this skill. Installed prompt falls back to one inline pass when Agent unavailable and requires disclosure of that fallback. Skip fixes changing intended behavior or extending far beyond reviewed diff.

The prose contract above is the current official documentation contract unless explicitly identified as installed evidence. Current docs are not proof that the installed account enables the command. See [shared evidence and limits](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md).

## Installed 2.1.332 evidence

The main command-object inventory does not establish this registration. Other embedded chunks and bundled resources are relevant. Absence from that inventory is not absence from the installed product.

The artifact agent's [registry](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry.json) and [dispatch excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) independently show that bundled factories become prompt commands, policy is checked before isEnabled, and menu visibility is a separate filter. Static declaration presence establishes packaged code, not account eligibility or a successful service call. Minified predicates remain unresolved unless the shared evidence map gives a resolved condition. No feature was enabled and no remote workflow was launched for this audit.

Absolute byte 326388000 contains the no-Agent inline fallback. Following Pn registers name:Ryn with a target argument and selects Ea versus Sa through Ie(n). Both prompts require fixing deduplicated findings while skipping behavior-changing or out-of-diff fixes. The fallback must be disclosed in the result.

## Jcode implementation and bounded comparison

- [crates/jcode-tui/src/tui/app/commands_review.rs:560](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:560): One-shot reviewer inspects focused diff and reports correctness findings.
- [crates/jcode-tui/src/tui/app/commands_review.rs:973](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:973): Local review dispatch.
- [crates/jcode-app-core/src/server/swarm_persistence.rs:679](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/swarm_persistence.rs:679): Swarm state persistence supports durable coordination.

The comparison checks both command dispatch in `crates/jcode-tui/src/tui/app/commands.rs` and `commands_dispatch.rs`, and the relevant tool/registry bodies above. A bounded exact-name search covered `crates/jcode-tui/src/tui/app`, `crates/jcode-base/src/skill.rs` and `crates/jcode-app-core/src/tool` for the assigned bundled command names. It found no direct handlers for the artifact, design, research, shipping or insight command names. This does not exclude user-installed skills, plugins, generic shell/MCP composition or functionality outside those paths. /mobile and disabled /goal are explicit exceptions. A matching personal skill is not a built-in distribution guarantee.

## Import recommendation

Package an original cleanup skill with bounded diff and explicit behavior-preservation checks. Keep it distinct from correctness review.

## Acceptance scenarios

- Four angles appear in results.
- No-agent environment discloses inline review.
- A proposed behavior change is skipped with reason.
- Relevant tests still pass after cleanup.

## Unknowns and evidence boundary

Account/server feature flags, organization policies, OAuth grants, hosted template availability, billing and successful cloud-side execution were not exercised. The recommended behavior is a proposed Jcode design, not an observed implementation. For documentation details beyond the command table, follow the feature page linked there. Installed handler tracing and artifact inventory reconciliation are recorded separately in the shared map.

Sources: [official command reference](https://code.claude.com/docs/en/commands.md), [skills](https://code.claude.com/docs/en/skills.md), [artifacts](https://code.claude.com/docs/en/artifacts.md), [workflows](https://code.claude.com/docs/en/workflows.md), [ship/steward](https://code.claude.com/docs/en/ship-command.md), [goal](https://code.claude.com/docs/en/goal.md).
