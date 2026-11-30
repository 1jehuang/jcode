# /steward
Claude commands: /steward, /ship:steward
Parity: Partial building blocks

Audit date: 2026-11-30. Jcode source baseline: 005fcbb160. Classification: **Partial building blocks**.

## Claude contract and gates

Watch an existing own PR without ship preparation/review. Handles CI, comments and conflicts, pushes fixes until merged/closed or seven-day limit. Alias ship:steward. Same local-session/tool/mode requirements as ship. It is separate from organization PR Steward and does not start where that service owns the PR.

The prose contract above is the current official documentation contract unless explicitly identified as installed evidence. Current docs are not proof that the installed account enables the command. See [shared evidence and limits](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md).

## Installed 2.1.332 evidence

The main command-object inventory does not establish this registration. Other embedded chunks and bundled resources are relevant. Absence from that inventory is not absence from the installed product.

The artifact agent's [registry](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry.json) and [dispatch excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) independently show that bundled factories become prompt commands, policy is checked before isEnabled, and menu visibility is a separate filter. Static declaration presence establishes packaged code, not account eligibility or a successful service call. Minified predicates remain unresolved unless the shared evidence map gives a resolved condition. No feature was enabled and no remote workflow was launched for this audit.

Absolute byte 354167812 defines steward registration and ship:steward alias with reviews:false, stop/terms and +bot syntax. The same chunk has watch ownership/termination logic and trusted-file change detection. Shared ship feature gating does not establish account availability until runtime evaluation.

## Jcode implementation and bounded comparison

- [crates/jcode-tui/src/tui/app/commands_review.rs:560](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:560): One-shot reviewer inspects focused diff and reports correctness findings.
- [crates/jcode-tui/src/tui/app/commands_review.rs:973](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:973): Local review dispatch.
- [crates/jcode-app-core/src/server/swarm_persistence.rs:679](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/swarm_persistence.rs:679): Swarm state persistence supports durable coordination.

The comparison checks both command dispatch in `crates/jcode-tui/src/tui/app/commands.rs` and `commands_dispatch.rs`, and the relevant tool/registry bodies above. A bounded exact-name search covered `crates/jcode-tui/src/tui/app`, `crates/jcode-base/src/skill.rs` and `crates/jcode-app-core/src/tool` for the assigned bundled command names. It found no direct handlers for the artifact, design, research, shipping or insight command names. This does not exclude user-installed skills, plugins, generic shell/MCP composition or functionality outside those paths. /mobile and disabled /goal are explicit exceptions. A matching personal skill is not a built-in distribution guarantee.

## Import recommendation

Add persistent PR-watch state, trusted comment authors, duplicate-watch exclusion and bounded retries. Reuse review helpers only when review is requested.

## Acceptance scenarios

- Starting steward does not create a PR or force review.
- Duplicate watcher is refused.
- New untrusted bot comment does not become an instruction.
- Seven-day expiry records why it stopped.

## Unknowns and evidence boundary

Account/server feature flags, organization policies, OAuth grants, hosted template availability, billing and successful cloud-side execution were not exercised. The recommended behavior is a proposed Jcode design, not an observed implementation. For documentation details beyond the command table, follow the feature page linked there. Installed handler tracing and artifact inventory reconciliation are recorded separately in the shared map.

Sources: [official command reference](https://code.claude.com/docs/en/commands.md), [skills](https://code.claude.com/docs/en/skills.md), [artifacts](https://code.claude.com/docs/en/artifacts.md), [workflows](https://code.claude.com/docs/en/workflows.md), [ship/steward](https://code.claude.com/docs/en/ship-command.md), [goal](https://code.claude.com/docs/en/goal.md).
