# /deep-research
Claude commands: /deep-research
Parity: Partial building blocks

Audit date: 2026-11-30. Jcode source baseline: 005fcbb160. Classification: **Partial building blocks**.

## Claude contract and gates

Dynamic workflow fans out web searches, fetches and cross-checks sources, votes on claims and produces a cited report. Requires WebSearch. Failed verification is unverified rather than refuted. Paid plans and API/Bedrock/Google Agent Platform/Foundry supported, Pro enables Dynamic workflows in config. Workflow permission approval applies.

The prose contract above is the current official documentation contract unless explicitly identified as installed evidence. Current docs are not proof that the installed account enables the command. See [shared evidence and limits](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md).

## Installed 2.1.332 evidence

The main command-object inventory does not establish this registration. Other embedded chunks and bundled resources are relevant. Absence from that inventory is not absence from the installed product.

The artifact agent's [registry](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry.json) and [dispatch excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) independently show that bundled factories become prompt commands, policy is checked before isEnabled, and menu visibility is a separate filter. Static declaration presence establishes packaged code, not account eligibility or a successful service call. Minified predicates remain unresolved unless the shared evidence map gives a resolved condition. No feature was enabled and no remote workflow was launched for this audit.

The main chunk recognizes deep-research in its bundled workflow-name list at absolute byte 317768133. The documented fanout/cross-check/vote implementation was not reconstructed from that recognition list. Host workflow gate iy at 310291068 independently checks runtime, organization policy, managed settings and enableWorkflows. Installed template-body parity remains unresolved.

## Jcode implementation and bounded comparison

- [crates/jcode-app-core/src/tool/websearch.rs:78](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/websearch.rs:78): Configured HTTP search with fallback engines.
- [crates/jcode-app-core/src/tool/webfetch.rs:70](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/webfetch.rs:70): Page fetch and conversion.
- [crates/jcode-app-core/src/server/swarm_persistence.rs:679](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/swarm_persistence.rs:679): Persistent worker coordination.

The comparison checks both command dispatch in `crates/jcode-tui/src/tui/app/commands.rs` and `commands_dispatch.rs`, and the relevant tool/registry bodies above. A bounded exact-name search covered `crates/jcode-tui/src/tui/app`, `crates/jcode-base/src/skill.rs` and `crates/jcode-app-core/src/tool` for the assigned bundled command names. It found no direct handlers for the artifact, design, research, shipping or insight command names. This does not exclude user-installed skills, plugins, generic shell/MCP composition or functionality outside those paths. /mobile and disabled /goal are explicit exceptions. A matching personal skill is not a built-in distribution guarantee.

## Import recommendation

Add a research recipe over swarm with a claim ledger, source snapshots and independent verification results. Distinguish unavailable evidence from contradictory evidence.

## Acceptance scenarios

- Two sources disagree and the report records it.
- Fetch rate limit leaves a claim unverified.
- Cancellation preserves collected citations and stops owned workers.

## Unknowns and evidence boundary

Account/server feature flags, organization policies, OAuth grants, hosted template availability, billing and successful cloud-side execution were not exercised. The recommended behavior is a proposed Jcode design, not an observed implementation. For documentation details beyond the command table, follow the feature page linked there. Installed handler tracing and artifact inventory reconciliation are recorded separately in the shared map.

Sources: [official command reference](https://code.claude.com/docs/en/commands.md), [skills](https://code.claude.com/docs/en/skills.md), [artifacts](https://code.claude.com/docs/en/artifacts.md), [workflows](https://code.claude.com/docs/en/workflows.md), [ship/steward](https://code.claude.com/docs/en/ship-command.md), [goal](https://code.claude.com/docs/en/goal.md).
