# Bundled workflows and artifacts

Audit date: 2026-11-30. Jcode baseline: `005fcbb160`. This map covers the original 22 delegated canonical names and ten later delegated comparisons, for 32 individual files. It separates prompt recipes, local controllers and hosted services because their import costs differ substantially.

## What is worth importing

| Group | Assigned comparisons | Jcode starting point | Recommendation |
| --- | --- | --- | --- |
| Guidance | [artifact-diagramming](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/artifact-diagramming.md), [dataviz](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/dataviz.md), [claude-api](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/claude-api.md), [simplify](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/simplify.md) | Skill loading, argument substitution, policy gates, Markdown rendering and review sessions | Write original guidance and deterministic validators. Keep content versioned separately from engine code. |
| Agent orchestration | [batch](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/batch.md), [deep-research](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/deep-research.md), [workflows](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/workflows.md) | Concurrent tool batch, persistent swarms, web search/fetch | Add reusable task recipes first. A resumable JavaScript orchestration runtime is a separate implementation. |
| PR lifecycle | [ship](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/ship.md), [steward](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/steward.md), [autofix-pr](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/autofix-pr.md), [ultrareview](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/ultrareview.md) | Local reviewer sessions, swarm persistence and cloud handoff | Bind a durable watch to repository, PR and head. Hosted cloud review and Anthropic billing have no local rename equivalent. |
| Published output | [artifact-capabilities](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/artifact-capabilities.md), [artifacts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/artifacts.md), [design](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/design.md), [design-login](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/design-login.md), [design-sync](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/design-sync.md), [motion](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/motion.md) | Session-owned Markdown/PDF panels and generic file output | Local files/gallery first. Hosted ACLs, runtime APIs, template discovery, concurrency and OAuth require a real service design. |
| Product integration | [web-setup](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/web-setup.md), [install-slack-app](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/install-slack-app.md), [mobile](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/mobile.md) | Jcode-specific login/cloud/mobile integration | Preserve product meaning. Claude mobile download and Jcode session handoff share a name but perform different actions. |
| Session completion and analysis | [goal](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/goal.md), [insights](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/insights.md) | Disabled goal command, durable initiatives, session data and skill engine | A completion evaluator differs from initiative tracking. Session analytics needs bounded local selection and redaction. |

## Additional delegated comparisons

The expanded scope includes [slides](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/slides.md), [whiteboard](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/whiteboard.md), [ship:review](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/ship-review.md), [ultraplan](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/ultraplan.md), [commit](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/commit.md) and [pr](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/pr.md). Current docs explicitly remove ultraplan even though installed controller and upsell records remain. Commit and pr are established through static bundled factories beyond the public table.

Four further resolved factories are [artifact-design](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/artifact-design.md), [cowork-plugin](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/cowork-plugin.md), [explain-usage](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/explain-usage.md) and [setup-claude / setup-cowork](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/setup-claude.md). Artifact-design and cowork-plugin set userInvocable:false. Their indexed names do not assert ordinary slash-menu support. The artifact agent's [bundled factory inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/bundled-skills.json) resolves names from explicit literals while leaving module reachability unproven. Resolved factory count is not a user-command count.

## Installed artifact identity and actual REA use

The supplied artifact is `/Users/siavash/.local/share/claude/versions/2.1.332`, size 383795280 bytes, SHA-256 `5b8214f8f082f3187420b27b4063b9b4f4d9412cd66ea436d6d1966ad582700f`.

REA `capture_process_scenario` executed that exact path with only `--version`, working directory `/Users/siavash/Projects/jcode`, timeout 10000 ms. Evidence ID `ev_9525b5ab6a271fd8debe9b388b7054e4e22d05777d9f6c85a2466dc05c290365` returned `2.1.332 (Claude Code)`, exit 0, quiesced cleanup and temporary root removed. No active native target was opened or closed. The capture inherited ambient environment and did not observe filesystem or network effects. Its digest is a prelaunch file sample, not atomic OS image binding.

Read-only static extraction reused the artifact agent's `extract.cjs` and `inventory.cjs`. The main command anchor belongs to file bytes 316198905 through 322536945, with embedded-source SHA-256 `ff1fa08908b4f9a785a836d6ce00668910a7ed6c6eec5291907ee4a97d77c504`. Per-command offsets in that inventory are relative to the embedded-source start. Other offsets below are absolute file byte offsets. This distinction matters for reproduction.

## Cross-chunk installed evidence

The main command-object inventory is incomplete for bundled skills because many register through factories and separate chunks. Direct bounded byte inspection found these additional declarations and handlers. This is static evidence, never a claim that the current account passed a gate.

| Command | Absolute byte location | Installed evidence |
| --- | ---: | --- |
| artifact-capabilities | 326208199 | `name:YA`, description supplies live capability roster and typed definitions. `YA="artifact-capabilities"` at 314246133. |
| artifact-diagramming | 326211860 | `name:Ayn`, `isEnabled:gs`, user-invocable, imports bundled Markdown. `Ayn` name constant and Markdown frontmatter at 380590510 independently establish identity. |
| batch | 326218502 | `Ac({name:"batch"...})`, 5 to 30 worktree agents, user-invocable and model invocation disabled. |
| claude-api | 326145304 | Named factory, `disableBridgeInvocation:!0`, `isEnabled:()=>!n`, language/reference file loader and constrained WebFetch domain. The closure's state was not evaluated. |
| dataviz | 326299311 | `name:LMr`, user-invocable, `SKILL_FILES` and `SKILL_MD` resource loaders. Name constant `LMr="dataviz"` in shared constants chunk. |
| design | 326308999 | `name:fTe`, bare-only subcommands, survives bundled kill switch, model invocation disabled, mode-sensitive policy gate. |
| design-sync | 326309810 | `$J` gate, `XAt` policy, user-only prompt and artifact/nowhere/standalone route switch. |
| motion | 326111197 | Artifact-type descriptor named motion, `rowFromHost:!0`. Template availability is host/account state. |
| simplify | 326388000 | Four-angle inline fallback text and following `Pn` registration select four-agent versus inline prompt via `Ie(n)`. Fallback must be disclosed. |
| ship/steward | 354166824 | Internal ship-local alias ship and steward alias ship:steward. Shared watcher records review selection, stop/terms, bot authors and never-merge instruction. |
| web-setup | 315947063 | claude-ai availability, `wut` gate, `m5` policy and hidden predicates `allow_remote_sessions` / `allow_quick_web_setup`. |
| goal | 336341575 | Immediate interactive controller and separate noninteractive local command with post-text routing. |
| workflows | 336348701 | Immediate local-jsx controller, gate `iy()`, control-request thin-client dispatch. |
| deep-research | 317768133 | Bundled workflow-name recognition list. This alone establishes recognition, not complete workflow implementation or its current template. Current workflow docs independently supply the contract. |

Main-inventory commands retain their exact declarations in individual files. Handler corroboration adds the following:

- `fro` at 319469478 requires `(It() || NXn()) && In("allow_remote_sessions")`; autofix-pr additionally rejects `ge()` sessions. The meanings of imported identity helpers require their own module bindings and were not guessed.
- `$J` at 316153732 requires `allow_design_sync`, rejects `yt()`, and requires `Kn()`. Adjacent messages distinguish standalone Design shutdown and migrated projects. Imported helper meanings were not inferred merely from names.
- Workflow gate `iy` at 310291068 calls `Ota`, which checks supported runtime, managed/user settings, `allow_workflows`, host availability and enableWorkflows. This is more than a menu entry.
- Ship gate chunk at 326180800 checks feature `tengu_ancient_backus`, disable environment flags, remote/local-agent context and session eligibility. The current docs add version/tool/mode requirements. Watch handler text around 354170000 enumerates termination reasons, including changed trusted files and plan mode.
- `rq` in its own chunk at 314649385 combines enablement/first-party/nonremote checks with entitlement. A same-named symbol in another chunk must not be assumed identical. This applies especially to short names such as `oA` and `Kf`.

## Current documentation and installed registry are separate evidence

Read on 2026-11-30: [commands](https://code.claude.com/docs/en/commands.md), [artifacts](https://code.claude.com/docs/en/artifacts.md), [workflows](https://code.claude.com/docs/en/workflows.md), [ship/steward](https://code.claude.com/docs/en/ship-command.md) and [goal](https://code.claude.com/docs/en/goal.md). Individual files state documented behavior and mark installed corroboration explicitly. Current docs can describe server-side rollouts or eligibility that this local account does not have.

Artifact publication is not a panel write. The official contract includes account-owned/shared lists, private-by-default publication, public/org sharing, concurrent-edit protection, account-scoped runtime capabilities, and special approval cases for runtime capabilities, plan mode, public updates and task-origin publication. Native terminal command availability does not establish hosted template access. Motion specifically excludes terminal and IDE despite packaged descriptors.

No pptx/docx/xlsx/pdf command files were added. Exact `name:"..."` searches across the complete supplied artifact did not establish them as shipped canonical commands, and the current command table contains none. That bounded result does not deny document generation or account-delivered skills. File format support alone is insufficient to create a slash-command entry.

## Jcode evidence and bounded absence

Implementation reads covered the command dispatch bodies, disabled mission/goal handler, mobile handoff handler, reviewer prompt and dispatch, skill loading and registry overlay resolution, concurrent batch executor, panel lifecycle, legacy viewer, web search/fetch and swarm persistence. Individual comparisons link exact source lines. Searches covered `crates/jcode-tui/src/tui/app`, `crates/jcode-base/src/skill.rs` and `crates/jcode-app-core/src/tool` for assigned names. No direct built-in handler appeared for artifact/design/research/shipping/insight commands within that boundary. User skills, plugins, generic shell/MCP tools and other paths remain outside that absence claim.

The strongest mismatches have positive implementation evidence: `/goal` explicitly prints disabled, `/mobile` moves and notifies a Jcode cloud session, and `batch` executes concurrent tool calls with a maximum count. None is a harmless Claude alias.

## Retained evidence and cleanup

Task scratch directory: `/Users/siavash/.jcode/scratch/bundled-parity-20261130`. It held the temporary anchor extraction, inventory JSON, current command-table snapshot and document writer. Small installed declarations and identity are retained in these Markdown files. Large proprietary source extraction is disposable and must not be committed. The REA process capture already removed its own temporary root.

Reconciled with the artifact agent's retained [registry](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry.json) and [focused excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json). The `Ac` wrapper at absolute byte 314120764 makes factory registrations prompt commands with source/loadedFrom bundled, preserves user/model invocation and policy metadata, and loads prompt resources. `nl` checks policy before isEnabled, availability filtering separately checks auth profile, and menu filtering excludes rowFromHost entries. Thus packaged presence, registry membership, menu visibility and invocation eligibility are separate claims. The retained registry also shows ultrareview/autofix upsell records, so a displayed command need not route to the operative controller. No account eligibility was inferred from those upsells.

The original 22 command documents passed required-section checks and 68 linked source path/line checks. After expansion, the shared validator checked all 32 owned command files and this map, with zero owned errors or warnings for metadata, absolute local links and line ranges. The task-owned scratch directory was removed after retaining the small evidence above. No source changes, settings writes, commits, pushes or native target lifecycle actions were performed.
