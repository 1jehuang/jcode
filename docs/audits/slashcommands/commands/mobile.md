# /mobile
Claude commands: /mobile, /ios, /android
Parity: Name collision, different behavior

Audit date: 2026-11-30. Jcode source baseline: 005fcbb160. Classification: **Name collision, different behavior**.

## Claude contract and gates

Show QR code for downloading Claude mobile app. Installed aliases ios/android, requires Ink UI. It does not itself migrate the current CLI session.

The prose contract above is the current official documentation contract unless explicitly identified as installed evidence. Current docs are not proof that the installed account enables the command. See [shared evidence and limits](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md).

## Installed 2.1.332 evidence

At extracted source offset 3323611: `{type:"local-jsx",name:"mobile",aliases:["ios","android"],description:"Show QR code to download the Claude mobile app",requires:{ink:!0}}`

The artifact agent's [registry](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry.json) and [dispatch excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) independently show that bundled factories become prompt commands, policy is checked before isEnabled, and menu visibility is a separate filter. Static declaration presence establishes packaged code, not account eligibility or a successful service call. Minified predicates remain unresolved unless the shared evidence map gives a resolved condition. No feature was enabled and no remote workflow was launched for this audit.

## Jcode implementation and bounded comparison

- [crates/jcode-tui/src/tui/app/commands_cloud.rs:169](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_cloud.rs:169): Checks Jcode login before mobile handoff.
- [crates/jcode-tui/src/tui/app/commands_cloud.rs:442](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_cloud.rs:442): Cloud move and mobile notification integration.
- [crates/jcode-tui/src/tui/app/commands_cloud_tests.rs:18](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_cloud_tests.rs:18): Mobile parsing regression coverage.

The comparison checks both command dispatch in `crates/jcode-tui/src/tui/app/commands.rs` and `commands_dispatch.rs`, and the relevant tool/registry bodies above. A bounded exact-name search covered `crates/jcode-tui/src/tui/app`, `crates/jcode-base/src/skill.rs` and `crates/jcode-app-core/src/tool` for the assigned bundled command names. It found no direct handlers for the artifact, design, research, shipping or insight command names. This does not exclude user-installed skills, plugins, generic shell/MCP composition or functionality outside those paths. /mobile and disabled /goal are explicit exceptions. A matching personal skill is not a built-in distribution guarantee.

## Import recommendation

Preserve Jcode session handoff semantics and label them clearly. Add app-download help under a separate explicit action if useful.

## Acceptance scenarios

- Unauthenticated Jcode user gets login guidance.
- Handoff push failure reports cloud session still exists.
- Download help never triggers cloud move.

## Unknowns and evidence boundary

Account/server feature flags, organization policies, OAuth grants, hosted template availability, billing and successful cloud-side execution were not exercised. The recommended behavior is a proposed Jcode design, not an observed implementation. For documentation details beyond the command table, follow the feature page linked there. Installed handler tracing and artifact inventory reconciliation are recorded separately in the shared map.

Sources: [official command reference](https://code.claude.com/docs/en/commands.md), [skills](https://code.claude.com/docs/en/skills.md), [artifacts](https://code.claude.com/docs/en/artifacts.md), [workflows](https://code.claude.com/docs/en/workflows.md), [ship/steward](https://code.claude.com/docs/en/ship-command.md), [goal](https://code.claude.com/docs/en/goal.md).
