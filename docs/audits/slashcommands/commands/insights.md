# /insights
Claude commands: /insights
Parity: Partial data access, report gap

Audit date: 2026-11-30. Jcode source baseline: 005fcbb160. Classification: **Partial data access, report gap**.

## Claude contract and gates

Generate local recent-session HTML analysis of projects, habits, friction and features to try. Unavailable in cloud. Installed builtin prompt disables model invocation, requires workspace and policy allow_insights, lazily loads chunk-0ndek347.js.

The prose contract above is the current official documentation contract unless explicitly identified as installed evidence. Current docs are not proof that the installed account enables the command. See [shared evidence and limits](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md).

## Installed 2.1.332 evidence

At extracted source offset 4051353: `{type:"prompt",name:"insights",description:"Generate a report analyzing your Claude Code sessions",contentLength:0,progressMessage:"analyzing your sessions",source:"builtin",disableModelInvocation:!0,policyGate:{policy:"allow_insights"},requires:{workspace:!0},async getPromptForCommand(e,n){let r=(await import("/$bunfs/root/chunk-0ndek347.js")).default;if(r.type!=="prompt")throw Error("unreachable");return r.getPromptForCommand(e,n)}}`

The artifact agent's [registry](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry.json) and [dispatch excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) independently show that bundled factories become prompt commands, policy is checked before isEnabled, and menu visibility is a separate filter. Static declaration presence establishes packaged code, not account eligibility or a successful service call. Minified predicates remain unresolved unless the shared evidence map gives a resolved condition. No feature was enabled and no remote workflow was launched for this audit.

## Jcode implementation and bounded comparison

- [crates/jcode-app-core/src/tool/skill.rs:131](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs:131): Skill load checks user-only/model-disabled policy and substitutes arguments.
- [crates/jcode-base/src/skill.rs:354](/Users/siavash/Projects/jcode/crates/jcode-base/src/skill.rs:354): Registry resolves working-directory overlays.
- [crates/jcode-base/src/skill.rs:1049](/Users/siavash/Projects/jcode/crates/jcode-base/src/skill.rs:1049): Slash invocation parser.

The comparison checks both command dispatch in `crates/jcode-tui/src/tui/app/commands.rs` and `commands_dispatch.rs`, and the relevant tool/registry bodies above. A bounded exact-name search covered `crates/jcode-tui/src/tui/app`, `crates/jcode-base/src/skill.rs` and `crates/jcode-app-core/src/tool` for the assigned bundled command names. It found no direct handlers for the artifact, design, research, shipping or insight command names. This does not exclude user-installed skills, plugins, generic shell/MCP composition or functionality outside those paths. /mobile and disabled /goal are explicit exceptions. A matching personal skill is not a built-in distribution guarantee.

The local data-access foundation is [session_search execute](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/session_search.rs:406), which validates bounded result and scan limits, and [conversation_search execute](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/conversation_search.rs:83), which reads current-session history and stats. Neither body creates the documented cross-session HTML usage report.

## Import recommendation

Add opt-in local session analytics with bounded date/project selection and redaction. Separate deterministic aggregates from model interpretations.

## Acceptance scenarios

- Excluded project never enters model input.
- Report links local evidence for aggregate counts.
- Empty history yields useful empty state.
- Cloud history is not silently fetched.

## Unknowns and evidence boundary

Account/server feature flags, organization policies, OAuth grants, hosted template availability, billing and successful cloud-side execution were not exercised. The recommended behavior is a proposed Jcode design, not an observed implementation. For documentation details beyond the command table, follow the feature page linked there. Installed handler tracing and artifact inventory reconciliation are recorded separately in the shared map.

Sources: [official command reference](https://code.claude.com/docs/en/commands.md), [skills](https://code.claude.com/docs/en/skills.md), [artifacts](https://code.claude.com/docs/en/artifacts.md), [workflows](https://code.claude.com/docs/en/workflows.md), [ship/steward](https://code.claude.com/docs/en/ship-command.md), [goal](https://code.claude.com/docs/en/goal.md).
