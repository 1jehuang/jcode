# Import backlog

This is a proposed implementation order based on the 2026-11-30 audit. It does not authorize or report implementation. The [coverage matrix](/Users/siavash/Projects/jcode/docs/audits/slashcommands/07-coverage-matrix.md) links the individual comparisons. The [Jcode reverse map](/Users/siavash/Projects/jcode/docs/audits/slashcommands/09-jcode-capabilities-to-reuse.md) identifies existing features to retain and reuse.

## First resolve command meaning and routing

A large alias patch would introduce conflicts. Several familiar names already perform different actions in Jcode. Give these decisions priority before importing new spellings.

| Conflict | Current Jcode behavior | Proposed direction | Acceptance boundary |
| --- | --- | --- | --- |
| `/reset` | Review and explicitly confirm a provider usage reset | Retain it, add `/new` for a fresh conversation, explain the collision in migration help | A fresh-session alias cannot spend a reset. A quota action cannot silently discard context |
| `/continue` | Resume eligible interrupted live sessions on connected routes | Preserve this operation or move it through a documented migration before using the name as `/resume` | Distinguish attaching a saved conversation from restarting multiple live sessions |
| `/color` | Alias for persisted TUI palette configuration | Keep palette management under `/colors`. Add session color only through an explicit compatibility choice | Session prompt color must not rewrite global palette roles |
| `/stats` | Productivity report and dashboard generation | Preserve analytics and make the usage-tab alias decision explicit | Opening usage cannot unexpectedly generate a shareable report |
| `/diff` | Configure diff rendering | Offer change review as a separate action or explicit subcommand | Viewing a diff must not change saved rendering preferences |
| `/memory` | Toggle the memory feature | Keep on/off/status subcommands and add a separate editor/browser | Opening instruction files must not disable memory |
| `/agents` | Select session instructions and role models | Preserve the picker and expose subagent definitions as a separate section | A session profile cannot claim agent tool or isolation enforcement it does not implement |
| `/plan` | Submit a prompt that requests a plan card and no edits | Introduce enforced planning state at the tool boundary | Writes remain blocked or require the declared transition, including shell and MCP paths |
| `/fast`, `/restart`, `/keybindings` | Provider tier controls, current-binary restart, and binding diagnostics | Preserve provider and lifecycle semantics, add explicit Claude-like operations where useful | Cost, persistence and binary selection must match the UI description |

See [command resolution and clients](/Users/siavash/Projects/jcode/docs/audits/slashcommands/06-resolution-and-client-behavior.md) for the architectural prerequisite. One descriptor should drive canonical names, aliases, help, completion, argument validation, supported clients and busy-state policy. Each adapter must keep ownership of its own presentation and route stateful changes to the correct host.

This work should land with a migration note for embedded commands. Jcode deliberately executes registered built-ins found inside prose. Claude documents execution only at the start of a message while still offering embedded completion. The existing [boundary tests](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/tests/slash_command_boundaries.rs:32) encode Jcode's current behavior. Compatibility work must change that contract deliberately.

## Then add commands backed by existing capabilities

These are the best candidates for small changes. They still need exact argument and client contracts, not only names in the completion table.

| Work item | Reuse | Delivery check |
| --- | --- | --- |
| `/new`, named `/clear`, `/resume <id or name>`, `/branch` | Session reset, rename, picker loading and clone routines | Old conversations remain resumable, branch histories diverge, ambiguous names do not select silently |
| `/export [filename]`, `/copy [N]` | Session message model and transcript display | Render readable text, refuse accidental overwrite, validate response index and provide a file fallback |
| `/effort status`, validated reset-to-default | Provider effort queries and setters | Query does not mutate. Unsupported values report capabilities. The next provider request matches the shown setting |
| `/release-notes`, status composition and explicit keybinding editing | Existing changelog, info, auth and keymap diagnostics | Aliases expose matching behavior. Opening settings does not change them |
| `/code-review`, `/verify`, `/subtask` compatibility | Review/judge/subagent and test workflows | Parse the accepted target and options. Separate proposed findings from applying fixes or posting comments |
| Skill refresh and clearer extension errors | Skill registry reload, plugin management and MCP management | Changes update completion and invocation without restart. Missing, disabled and conflicting names produce distinct messages |

The individual reports refine each item. For example, Jcode's `/review` launches a separate review session, while Claude's `/code-review` skill accepts target and effort options. Alias work must preserve those distinctions.

## Context, planning and extensibility need backend work

Focused compaction, automatic compaction thresholds, context budget visualization and selected-range rewind summaries are useful imports. Start with a shared request representation that carries instructions, retained ranges and provenance. Preserve tool-call/result pairing, provider state, recoverability and model-specific context policy. The user-visible context view must separate estimates from observed usage.

Plan mode, permission rules, sandboxing and tool allowlists belong at enforcement boundaries. A planning prompt is a useful UI workflow, but does not establish that tools cannot write. Likewise, imported agent or skill frontmatter must not promise tool restrictions, a sandbox or a worktree unless Jcode enforces those fields. [plan](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/plan.md), [permissions](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/permissions.md), and [sandbox](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/sandbox.md) describe separate gaps.

For custom commands, distinguish local UI commands, prompt skills, dynamic workflows, plugin hooks and MCP prompts. Add structured arguments and skill stacking only after precedence, duplicate names and ownership are defined. Claude's static artifact includes generated fallback commands and multiple implementations for the same name. Copying a visible name alone would miss both gating and dispatch.

## Durable workflows should share a scheduler

Claude's background agents, goals, loops, schedules and PR watches overlap with Jcode's swarm, todo, background tasks, scheduling and overnight work. They have different lifetime and ownership contracts. A shell in the background, a detached conversation and a cloud job are separate objects.

Build one durable workflow lifecycle with persisted identity, parent/workspace ownership, status, cancellation, restart recovery, authentication requirements and a place to report completion. Then adapt `/background`, `/fork`, `/goal`, `/loop`, `/schedule`, `/batch`, `/ship` and `/steward` to that lifecycle where their capabilities are supported. Preserve Jcode's existing supervision and provider flexibility.

For PR workflows, acceptance must cover a moving PR head, delayed checks, stale comments, cancellation, failed pushes, and externally required approval. A generated prompt telling an agent to watch does not prove a durable watch exists. Posting, merging and publishing remain explicit effects of the chosen workflow.

## Cloud, artifacts and commercial features need product decisions

Artifacts, design publishing, slide generation, mobile continuation, browser integrations and cloud sessions depend on services and clients beyond this repository. The [bundled workflow map](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md) separates reusable agent workflows from product-specific infrastructure.

Prefer provider-neutral building blocks for artifacts, share links, rendering, session handoff and authoring. Do not add a command that presents an Anthropic-only service as available through every Jcode provider. Account-gated commands need a clear availability explanation and a useful local fallback where one exists.

Usage resets, credit purchases, subscriptions, referrals and upgrades are not generic aliases. Preserve target account and provider identity, and distinguish a read-only review from a paid or quota-spending action. Heap dumps and vendor internal commands should remain diagnostic candidates until there is a concrete Jcode equivalent with an evidence and privacy contract.

## Implementation exit criteria

A command is ready when registration, help, completion and dispatch agree on supported arguments and clients. Verify local TUI, connected TUI, disconnection, SSH and ACP wherever the descriptor claims support. For unsupported clients, return an explicit capability result rather than treating a built-in as a missing skill or ordinary model prompt.

Exercise each stateful operation during a running turn, after resume, after a model switch, and across restart where persistence is promised. Preserve drafts and attachments. Validate backend effects rather than only menu text. The scenarios in the individual reports are the starting acceptance list, not a claim that those tests have already passed.
