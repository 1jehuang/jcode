# /artifact-capabilities
Claude commands: /artifact-capabilities
Parity: Service gap

Audit date: 2026-11-30. Jcode source baseline: 005fcbb160. Classification: **Service gap**.

## Claude contract and gates

Runtime reference for published artifact connector calls, uploads, sampling, persistence and downloads, scoped to account capabilities. Requires artifact availability.

The prose contract above is the current official documentation contract unless explicitly identified as installed evidence. Current docs are not proof that the installed account enables the command. See [shared evidence and limits](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md).

## Installed 2.1.332 evidence

The main command-object inventory does not establish this registration. Other embedded chunks and bundled resources are relevant. Absence from that inventory is not absence from the installed product.

The artifact agent's [registry](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry.json) and [dispatch excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) independently show that bundled factories become prompt commands, policy is checked before isEnabled, and menu visibility is a separate filter. Static declaration presence establishes packaged code, not account eligibility or a successful service call. Minified predicates remain unresolved unless the shared evidence map gives a resolved condition. No feature was enabled and no remote workflow was launched for this audit.

Absolute artifact byte 326208199 registers name:YA. The same factory fetches a live versioned roster, pins a contract when attached, loads typed definitions and returns a reduced prompt when roster fetching fails. Gate ds at 326206936 is oA() && Lho() && !nd(). Imported predicate identities and account outcomes remain unresolved.

## Jcode implementation and bounded comparison

- [crates/jcode-app-core/src/tool/panel.rs:55](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/panel.rs:55): Panel lifecycle validates inputs and uses session-owned page IDs.
- [crates/jcode-app-core/src/tool/side_panel.rs:44](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/side_panel.rs:44): Viewer accepts Markdown/PDF, rather than a hosted arbitrary web application.
- [crates/jcode-app-core/src/tool/skill.rs:131](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs:131): Reusable guidance can load as a skill.

The comparison checks both command dispatch in `crates/jcode-tui/src/tui/app/commands.rs` and `commands_dispatch.rs`, and the relevant tool/registry bodies above. A bounded exact-name search covered `crates/jcode-tui/src/tui/app`, `crates/jcode-base/src/skill.rs` and `crates/jcode-app-core/src/tool` for the assigned bundled command names. It found no direct handlers for the artifact, design, research, shipping or insight command names. This does not exclude user-installed skills, plugins, generic shell/MCP composition or functionality outside those paths. /mobile and disabled /goal are explicit exceptions. A matching personal skill is not a built-in distribution guarantee.

## Import recommendation

Define a versioned Jcode viewer capability manifest and load its reference before generating runtime calls. Never reuse window.claude APIs against a local panel.

## Acceptance scenarios

- Reject an undeclared connector call.
- Show unsupported capability before publish.
- Reopening a saved page preserves its declared capability version.

## Unknowns and evidence boundary

Account/server feature flags, organization policies, OAuth grants, hosted template availability, billing and successful cloud-side execution were not exercised. The recommended behavior is a proposed Jcode design, not an observed implementation. For documentation details beyond the command table, follow the feature page linked there. Installed handler tracing and artifact inventory reconciliation are recorded separately in the shared map.

Sources: [official command reference](https://code.claude.com/docs/en/commands.md), [skills](https://code.claude.com/docs/en/skills.md), [artifacts](https://code.claude.com/docs/en/artifacts.md), [workflows](https://code.claude.com/docs/en/workflows.md), [ship/steward](https://code.claude.com/docs/en/ship-command.md), [goal](https://code.claude.com/docs/en/goal.md).
