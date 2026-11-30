# /design-login
Claude commands: /design-login
Parity: Product-specific service

Audit date: 2026-11-30. Jcode source baseline: 005fcbb160. Classification: **Product-specific service, do not clone**.

## Claude contract and gates

Authorize standalone claude.ai/design design-system access for design-sync. Installed command gates on $J() with policyGate XAt. Docs warn standalone Design closes by December 14, 2026 and this login is distinct from artifact authentication.

The prose contract above is the current official documentation contract unless explicitly identified as installed evidence. Current docs are not proof that the installed account enables the command. See [shared evidence and limits](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md).

## Installed 2.1.332 evidence

At extracted source offset 3313983: `{type:"local-jsx",name:"design-login",description:"Authorize design-system access for /design-sync with your claude.ai account",isEnabled:()=>$J(),policyGate:XAt}`

The artifact agent's [registry](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry.json) and [dispatch excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) independently show that bundled factories become prompt commands, policy is checked before isEnabled, and menu visibility is a separate filter. Static declaration presence establishes packaged code, not account eligibility or a successful service call. Minified predicates remain unresolved unless the shared evidence map gives a resolved condition. No feature was enabled and no remote workflow was launched for this audit.

## Jcode implementation and bounded comparison

- [crates/jcode-app-core/src/tool/skill.rs:131](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs:131): Skill load checks user-only/model-disabled policy and substitutes arguments.
- [crates/jcode-base/src/skill.rs:354](/Users/siavash/Projects/jcode/crates/jcode-base/src/skill.rs:354): Registry resolves working-directory overlays.
- [crates/jcode-base/src/skill.rs:1049](/Users/siavash/Projects/jcode/crates/jcode-base/src/skill.rs:1049): Slash invocation parser.

The comparison checks both command dispatch in `crates/jcode-tui/src/tui/app/commands.rs` and `commands_dispatch.rs`, and the relevant tool/registry bodies above. A bounded exact-name search covered `crates/jcode-tui/src/tui/app`, `crates/jcode-base/src/skill.rs` and `crates/jcode-app-core/src/tool` for the assigned bundled command names. It found no direct handlers for the artifact, design, research, shipping or insight command names. This does not exclude user-installed skills, plugins, generic shell/MCP composition or functionality outside those paths. /mobile and disabled /goal are explicit exceptions. A matching personal skill is not a built-in distribution guarantee.

## Import recommendation

Do not add a misleading login alias. Add provider-specific OAuth only if a supported design-system service is actually integrated.

## Acceptance scenarios

- A successful unrelated Jcode login never implies design-system authorization.
- Expired service authorization produces a targeted sign-in action.

## Unknowns and evidence boundary

Account/server feature flags, organization policies, OAuth grants, hosted template availability, billing and successful cloud-side execution were not exercised. The recommended behavior is a proposed Jcode design, not an observed implementation. For documentation details beyond the command table, follow the feature page linked there. Installed handler tracing and artifact inventory reconciliation are recorded separately in the shared map.

Sources: [official command reference](https://code.claude.com/docs/en/commands.md), [skills](https://code.claude.com/docs/en/skills.md), [artifacts](https://code.claude.com/docs/en/artifacts.md), [workflows](https://code.claude.com/docs/en/workflows.md), [ship/steward](https://code.claude.com/docs/en/ship-command.md), [goal](https://code.claude.com/docs/en/goal.md).
