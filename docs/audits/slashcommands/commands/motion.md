# /motion
Claude commands: /motion
Parity: Service gap

Audit date: 2026-11-30. Jcode source baseline: 005fcbb160. Classification: **Service gap**.

## Claude contract and gates

Create an animation as a Claude Motion artifact. Docs restrict to Desktop local sessions and Anthropic cloud, v2.1.323+, Team/Enterprise with Motion template, excluding terminal and IDE. Installed type descriptor says rowFromHost:true.

The prose contract above is the current official documentation contract unless explicitly identified as installed evidence. Current docs are not proof that the installed account enables the command. See [shared evidence and limits](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md).

## Installed 2.1.332 evidence

The main command-object inventory does not establish this registration. Other embedded chunks and bundled resources are relevant. Absence from that inventory is not absence from the installed product.

The artifact agent's [registry](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry.json) and [dispatch excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) independently show that bundled factories become prompt commands, policy is checked before isEnabled, and menu visibility is a separate filter. Static declaration presence establishes packaged code, not account eligibility or a successful service call. Minified predicates remain unresolved unless the shared evidence map gives a resolved condition. No feature was enabled and no remote workflow was launched for this audit.

Absolute byte 326111197 has the motion artifact-type descriptor with rowFromHost:true. The surrounding prompt asks the model to discover a NEW published artifact type, so a local descriptor is insufficient to establish a usable account template.

## Jcode implementation and bounded comparison

- [crates/jcode-app-core/src/tool/panel.rs:55](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/panel.rs:55): Panel lifecycle validates inputs and uses session-owned page IDs.
- [crates/jcode-app-core/src/tool/side_panel.rs:44](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/side_panel.rs:44): Viewer accepts Markdown/PDF, rather than a hosted arbitrary web application.
- [crates/jcode-app-core/src/tool/skill.rs:131](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs:131): Reusable guidance can load as a skill.

The comparison checks both command dispatch in `crates/jcode-tui/src/tui/app/commands.rs` and `commands_dispatch.rs`, and the relevant tool/registry bodies above. A bounded exact-name search covered `crates/jcode-tui/src/tui/app`, `crates/jcode-base/src/skill.rs` and `crates/jcode-app-core/src/tool` for the assigned bundled command names. It found no direct handlers for the artifact, design, research, shipping or insight command names. This does not exclude user-installed skills, plugins, generic shell/MCP composition or functionality outside those paths. /mobile and disabled /goal are explicit exceptions. A matching personal skill is not a built-in distribution guarantee.

## Import recommendation

Support local animation files and preview through a documented viewer. Do not advertise a hosted Motion template without an actual service contract.

## Acceptance scenarios

- Terminal user receives a local export path.
- Unsupported template fails before publishing.
- Animation has a reduced-motion or static alternative.

## Unknowns and evidence boundary

Account/server feature flags, organization policies, OAuth grants, hosted template availability, billing and successful cloud-side execution were not exercised. The recommended behavior is a proposed Jcode design, not an observed implementation. For documentation details beyond the command table, follow the feature page linked there. Installed handler tracing and artifact inventory reconciliation are recorded separately in the shared map.

Sources: [official command reference](https://code.claude.com/docs/en/commands.md), [skills](https://code.claude.com/docs/en/skills.md), [artifacts](https://code.claude.com/docs/en/artifacts.md), [workflows](https://code.claude.com/docs/en/workflows.md), [ship/steward](https://code.claude.com/docs/en/ship-command.md), [goal](https://code.claude.com/docs/en/goal.md).
