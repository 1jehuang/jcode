# 02. Session and transcript services

Status: proposed production build track at baseline `27477f0df7`. This plan separates child-verified source behavior, older audit findings, proposed modules, and runtime acceptance that has not run. Tracks 01 through 08 may build independent modules in parallel. This track's consumers wait for S1, S2, and S3 below. Tracks 09 through 12 remain serial integration and release stages.

## Goal, command coverage, and limits

Extract reusable session lifecycle, restoration, transcript selection/rendering, compaction/context, checkpoint and summary services. Every client must invoke the same authoritative operation without reimplementing persistence or assuming that its displaying machine owns the session.

| Covered family and spellings | Production contract and preservation requirement |
| --- | --- |
| `/clear`, proposed `/new`, optional previous-title argument | Save and retain resumable source, create fresh ID, preserve chosen routing and workspace according to explicit policy, reset model context and transient session state. Preserve `/reset` as usage-reset review, never silently alias it |
| `/resume`, `/sessions`, `/session`, ID/title lookup | Exact ID, unique title and explicit ambiguity outcomes, live attach versus detached restore, draft preservation and cancellation |
| `/continue`, `/resumeall`, `/resume-all` | Preserve eligible live-set continuation as a distinct operation. Do not invent `/continue-all` or replace it with single-session resume |
| `/branch`, `/fork`, `/split`, optional branch/fork prompt | Clone provenance, switch-current versus open-terminal versus background task are explicit different intents. Unattended execution handoff belongs to track 05 |
| `/rename`, `/name` migration alias, clear-title | Stable IDs, sanitized labels, generated-name operation with visible model cost and failure handling |
| `/save`, `/unsave`, active-session navigation, catchup/back | Preserve durable metadata and attention/navigation semantics from the final source inventory. Navigation does not mutate transcript content |
| `/transcript`, `/transcript path`, proposed `/export`, `/copy N` | Storage inspection remains distinct from human transcript rendering, reply/block selection and destination creation. Clipboard/open-file effects belong to the displaying-client adapter |
| `/rewind`, proposed `/checkpoint`, `/undo` compatibility disposition, `/rewind undo` | Conversation/files/both restoration and previous-rewind undo remain distinct. Selected-range summarize actions never restore files |
| `/compact [instructions]`, `/compact mode ...`, proposed `/autocompact` | Focus instructions and policy/threshold are separate typed fields, preserve supported modes and provider-managed refusal |
| `/context [all]`, `/fix`, `/transfer` summary preparation | Request-derived budget accounting, explicit estimates, safe emergency recovery, handoff summary/provenance. Transfer transport is track 07 |
| `/btw` | Preserve existing durable terminal fork meaning through an explicit compatibility decision. A proposed transient side-question mode uses an immutable request snapshot and temporary answers, excludes parent history/context and resumable child creation, and supports recall/cancel independently of the main turn |
| Prompt history/search concept | Session/global ownership is explicit, multiline recall never executes automatically, reverse search preserves draft/cursor. `/history` is not an established current Claude command and is introduced only as a deliberate Jcode contract |
| proposed `/recap` | Transient cached orientation, no transcript rewrite, rename or context mutation |

The audited `/import` migrates configuration, instructions, MCP, agents and skills. Its workflow belongs to the extensibility track, not transcript import. A transcript ingest API is added only for a verified existing migration/remote consumer with a documented format and trust model. No unsupported transcript slash command is invented here. Remote-session URL/QR presentation under Claude's `/session` is a track 07 concern and must preserve Jcode's existing session-picker meaning.

## Evidence and entry conditions

Planning inputs are the [session/configuration map](/Users/siavash/Projects/jcode/docs/audits/slashcommands/03-session-and-configuration-map.md), [reuse map](/Users/siavash/Projects/jcode/docs/audits/slashcommands/09-jcode-capabilities-to-reuse.md), and individual [clear](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/clear.md), [resume](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/resume.md), [branch](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/branch.md), [fork](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/fork.md), [rewind](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/rewind.md), [compact](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/compact.md), [autocompact](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/autocompact.md), [context](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/context.md), [export](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/export.md), [copy](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/copy.md), and [recap](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/recap.md) reports. Older audit links cite `005fcbb160` and require baseline reconciliation.

Retained source evidence is the [session/provider investigation](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/session-provider-services.md:1). Product sources have no diff between the audit baseline and required baseline, but route-priority conclusions needed correction. Verified full chains follow. They are source inspection, not runtime passes.

| Verified path | Observed behavior and required service work |
| --- | --- |
| [local dispatch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:229) → [clear handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1691) → [reset](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:302) → Session save/create and UI reset; connected [clear](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/key_handling.rs:1195) → [backend](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/backend.rs:718) → [server transition](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_session.rs:122) → SessionId/TurnState/Done | Local save is best-effort. Connected UI clears before acknowledgement. Server leases/registers replacement before publication and detaches only requesting viewer. Preserve canonical old runtime for peers and reconcile authoritative rejection |
| [picker](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/inline_interactive.rs:2478) → [selection](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/inline_interactive.rs:2899) → ResumeTarget import resolution/workspace handoff; connected [resume send](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/backend.rs:941) → [dispatch cwd override](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_lifecycle.rs:1977) → [resume service](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_session.rs:1241) → [publication authority](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/session_manager.rs:1) → [restore](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/agent/session_restore.rs:49) → History/ModelChanged/plan and save | Reserve before session/connection/Agent guards. Restore failure keeps source. History failure after publication does not undo switch. Cwd can use current connection override, not historical cwd. Model/effort restore failures log while load succeeds, so expose serving-route warning |
| [SSH pre-gate routing](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/key_handling.rs:353) → [SSH sessions](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/ssh_sessions.rs:1) → [server session inspection](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/runtime_ssh_sessions.rs:112) → target History/navigation state | SSH already supports resume/session ID, back/save/fork/transfer/transcript. Navigation prevents overlap and restores on request error. Text child prompts currently omit images. Earlier audit rejection-list conclusions are superseded |
| [continue aliases](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/key_handling.rs:528) → [dispatch](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_lifecycle.rs:2056) → [live continuation](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_actions.rs:981) → [result view](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/server_event_handlers.rs:232) | Only eligible live sessions owing continuation, not archived history. Recovery intent delivered only after launch accepted |
| [local fork](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1243) → [clone](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:694) → [terminal launch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:757); connected [split](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_actions.rs:790) → [snapshot clone](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/session_transfer_snapshot.rs:13) / [handoff](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/session_transfer_snapshot.rs:99) | Local clone omits account pins, effort, context cap and worker overrides. Daemon clone preserves AccountInheritance but omits effort/context cap. Busy fork uses persisted snapshot. Corrupt snapshot is error. Launch/todo-save failure can leave durable child. Define complete inheritance and partial receipt, never claim current copying is complete |
| [rewind UI](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/rewind.rs:142) → [checkpoint service](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_checkpoint.rs:124) → [stored rewind](/Users/siavash/Projects/jcode/crates/jcode-base/src/session/rewind.rs:18) → [pending intent/save](/Users/siavash/Projects/jcode/crates/jcode-base/src/session/persistence.rs:657) / [recovery](/Users/siavash/Projects/jcode/crates/jcode-base/src/session/persistence.rs:21) → [Agent reset](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/agent/conversation_reset.rs:65) → [provider reset fanout](/Users/siavash/Projects/jcode/crates/jcode-base/src/provider/conversation_lifecycle.rs:14) → History/error | Inclusive rendered targets map to stored IDs. Durable pending rewind may commit despite cleanup error. Provider reset stays pending on failure. Undo is process-memory one step, not durable file/upstream restoration |
| [compact dispatch](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_lifecycle.rs:2436) → [manual request](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/agent/compaction.rs:54) → [task generation](/Users/siavash/Projects/jcode/crates/jcode-base/src/compaction.rs:1204) → [native/text fallback](/Users/siavash/Projects/jcode/crates/jcode-base/src/compaction/summary_generation.rs:4) → [apply](/Users/siavash/Projects/jcode/crates/jcode-base/src/compaction.rs:1272) → [poll/persist](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/agent/compaction.rs:32) | Accepted generation is not summary completion/durability. Pair-safe cutoff, refusal/empty rejection and stale cutoff already exist. Reset has no explicit task Drop abort here, so add owned cancellation/generation tests |
| [local context](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui.rs:1914) / [runtime context](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/runtime_commands.rs:166) → [request ingredients](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/agent/prompting.rs:59) | Current debug context excludes pending memory and does not freeze a new request. New accounting labels that uncertainty instead of equating transcript size with next request |
| [Session fields](/Users/siavash/Projects/jcode/crates/jcode-base/src/session.rs:72) → [save/journal](/Users/siavash/Projects/jcode/crates/jcode-base/src/session/persistence.rs:689) / [journal metadata](/Users/siavash/Projects/jcode/crates/jcode-base/src/session/journal.rs:10) → [load repair](/Users/siavash/Projects/jcode/crates/jcode-base/src/session/persistence.rs:431) → [durability primitives](/Users/siavash/Projects/jcode/crates/jcode-storage/src/lib.rs:526) | Preserve metadata absence-versus-clear flags, stub guards, ID dedupe and torn-line repair. Atomic fast write is not fsync durability. Service tier/transport are not Session fields. Drafts and undo are separate |
| [rename/save service](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_actions.rs:610) → [Agent metadata mutation](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/agent/provider.rs:782) → save → SessionRenamed/cache invalidation; [transcript](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1505) → storage path; [export redaction](/Users/siavash/Projects/jcode/crates/jcode-base/src/session.rs:1264) / [client clipboard](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/helpers.rs:460) | Metadata mutates before failed save without rollback. Raw snapshot can lag journal. Existing JSON redaction leaves opaque and private metadata, so human sharing requires allowlist projection. Clipboard delivery remains client-local |

S-R1/S-R3 are source-supported for these inspected paths. Complete transitive closure is not claimed. Existing import ResumeTarget supports historical external session formats and must remain distinct from configuration `/import`. Remaining runtime behavior is an explicit acceptance gate. S-R2 uses the exact child-measured ledger below plus phase 00 inventory, with unreviewed runtime recovery modules assigned to their owners.

Entry requires those findings, K1 command grammar and target types for public binding, root-approved file locks, and storage fixtures with no real user history. Service algorithms and fixtures can proceed independently before K2. Invocation integration waits for K2.

## Proposed modules and owners

Prefer current crates and preserve existing persistence types. These are proposed extraction destinations, not existing facts. Final locations must follow the child-verified dependency graph.

```text
crates/jcode-session-types/src/command/        track 02 stable domain DTOs
  mod.rs                                    exports
  identity.rs                               SessionRef, revision and provenance
  transition.rs                             lifecycle requests and effect receipts
  transcript.rs                             TranscriptSelection and immutable snapshot metadata
  context.rs                                budget/summary policy DTOs
crates/jcode-app-core/src/session_commands/   track 02 orchestration
  mod.rs                                    narrow facade and handler registration
  lifecycle.rs                              clear/create/clone/rename metadata operations
  restore.rs                                reservation, provider restore and activation
  attachment.rs                             live canonical ownership and detach transitions
  transcript.rs                             snapshot acquisition and selection validation
  export.rs                                 human text/block rendering and export preparation
  compaction.rs                             focused summary and policy orchestration
  budget.rs                                 materialized-request category accounting
  rewind.rs                                 restoration transaction and undo receipt
  range_summary.rs                          summarize selected ranges without file restoration
  side_question.rs                           transient snapshot/answer state, distinct durable fork mode
  prompt_history.rs                          session/global search and recall ownership
  recap.rs                                  revision-keyed transient summary cache
  recovery.rs                               interrupted transition reconciliation
  tests/                                    persistence, provider and race fixtures
crates/jcode-base/src/session_lifecycle/       track 02 lower pure/persistence extraction
  snapshot.rs                               immutable transcript/provenance snapshots
  render.rs                                 shared text/block selection, no TUI dependency
  repository.rs                             durable session records and atomic metadata changes
```

Keep file snapshot/storage algorithms in their current cohesive lower crate where evidence identifies it. Extract there rather than pulling filesystem logic into app-core. Share export rendering with copy, diagnostics bundles and artifact consumers through a dependency-safe lower location if app-core would introduce a cycle. S-R3 must decide this from actual imports before implementation.

| Interface | Contract | Consumers |
| --- | --- | --- |
| `SessionRef` | Host authority, immutable session ID, expected revision, workspace identity, schema version. A title is a lookup label, never identity | Tracks 05/06/07/08 and all adapters |
| `SessionTransition` | Prepare source flush and target reservation, validate provider/workspace, commit authoritative activation, publish receipt, deliver snapshot. Recovery records distinguish precommit failure from postcommit delivery failure | Clear/resume/branch/attach/detach |
| `TransitionReceipt` | Source/target IDs, revisions, attachment ownership, committed effects, recoverable draft token, snapshot cursor, restoration outcome and retry rules | Clients, reconnect, operation ledger |
| `TranscriptSelection` | Immutable snapshot revision, visible/full/persisted-history selection, assistant ordinal, block/range identity and provenance. Explicit omissions and redaction policy | Export/copy, report bundles, artifacts |
| `ContextBudget` | Actual request composition categories, observed versus estimated counts, effective capacity, unknown fields, snapshot/model revision and provider-managed status | Context view, status widgets, compaction |
| `SummaryRequest` | Focus text, selected range, retained range, model/provider revision, provenance, cancellation token, pair-preservation constraints | Compact, range summary, recap, transfer |
| `CheckpointReceipt` | Eligible tracked paths, before/after versions, partial restore outcome, undo state, provider reset status, limitations | Rewind UI, CLI/ACP structured results |

## Tasks and sequencing

1. Finish S-R1 through S-R3 and record every existing alias, metadata field, restore consumer, file format and provider reconstruction path. Make a fixture for each persistence version currently supported. Do not infer provider conversation state from displayed messages.
2. Publish S1 with `SessionRef`, `TranscriptSelection`, transition receipt, context budget and summary request contracts. Resolve domain/shared DTO placement with K2. Tracks 05, 06 and 07 may now compile their identity and snapshot consumers.
3. Extract lifecycle, reservation and attachment logic while preserving canonical `SessionAgents`, mutation leases and live-viewer ownership. Define one durable commit point and recovery record. Delivering history after commit can fail without undoing an authoritative transition. Clients must reconcile from the receipt instead of clearing optimistically and guessing.
4. Implement exact ID/unique title lookup, duplicate-name selection and stable title sanitization. Preserve active source drafts until the transition succeeds. Add named clear, branch-current, terminal fork and background-fork intents with no accidental paid work. Track 05 owns background launch after the clone receipt.
5. Build immutable transcript snapshot and shared text/block rendering. Preserve messages, Unicode, code fences, tool results, compacted provenance and rewound ranges. Copy ordinals count assistant replies, not tool messages. Export destination creation is atomic create-new, with explicit authority and no overwrite race.
6. Extract compaction and actual request-budget accounting. Keep `mode`, focus instructions and threshold grammar disjoint. Requested/effective thresholds recompute on model changes, unsupported providers return capability outcomes, and failed summaries preserve the last usable request state. Retention must preserve tool-call/result pairing and required instruction precedence.
7. Implement selected-range summaries, checkpoint mode orchestration and undo recovery. Record file limitations, symlink/external-edit handling, partial failures and provider reset outcome. Do not claim shell or external edits were tracked unless source evidence and tests prove coverage.
8. Add revision-keyed recap caching, transient side-question isolation and transfer summary preparation. Preserve `/btw`'s durable-fork compatibility through explicit syntax or migration policy. Temporary side answers cannot enter parent context/history or create resumable children, and failure cannot stop the main turn. Keep prompt-history search separate from transcripts/checkpoints, preserve multiline drafts and never execute recalled text automatically. Keep generated summaries separate from authoritative transcript/history, model context, titles and files. Cancellation or stale revisions cannot overwrite new work.
9. Publish S2 with typed handlers, migration readers, failure/race fixtures and explicit unsupported outcomes. Root 09 later converges contracts and track 10 integrates adapters/removes duplicate lifecycle logic under locks.
10. Publish S3 after pre-cutover domain-service qualification against K3, independent of track 09/10 completion. Supply track 11 complete route/runtime scenarios. Full production acceptance repeats across every supported migrated client, real daemon isolation and external Desktop after track 10.

## Parallel lanes, dependencies, and locks

Lifecycle/restore, transcript/rendering, and context/checkpoint service lanes can work in disjoint proposed files after S1. Context and checkpoint share transcript revision contracts and must wait for snapshot semantics. Range summaries wait for compaction's pair-preservation contract. Background/remote handoff waits for S2 clone/transition receipts, rather than copying source state independently.

Track 02 owns the proposed modules and cohesive session-service extractions. Track 08 owns preference persistence and model/account controls, but must hand off model/context-limit revision changes to the budget service. Track 03 owns filesystem/trust policy. Track 05 owns unattended runtime launch and task cancellation. Track 07 owns transport/migration. Root track 10 owns shared old TUI dispatch, remote dispatch, server lifecycle entry files, ACP, CLI and protocol adapter edits. A named integrator alone edits session-type exports, crate roots and shared persistence schemas. Extraction from shared large files requires a serial root lock with a checked before/after consumer map.

## Migration, rollback, and data scope

Preserve source sessions during clear/branch/fork and maintain independent clone provenance. New metadata is versioned with tolerant older readers only where actual formats permit. Ship read support before writing changed records. Avoid a whole-history migration when additive records or lazy upgrade suffice. Migrate atomically with crash recovery, retain original fixtures/backups according to root release policy, and validate old/new readers before production writes.

Session IDs, tool associations, provider conversation/fork identity, model/account routing metadata, checkpoints, undo state, summary provenance, saved status and titles are in scope. Credential secrets are never copied into session records or exports. Host transfer needs track 07 ownership and integrity checks. Rollback must preserve new transcripts and report unsupported writes clearly. A downgraded process cannot silently truncate unknown records or reuse a provider conversation with inconsistent local history.

Clipboard and opening paths are client-local effects. Export rendering can run on the session owner, but writing a file requires an explicit destination authority and safe transfer. SSH never interprets the remote session's stored path as a laptop path. Export/copy/support snapshots default to the documented share selection and show omissions. They do not expose persistence JSON by pretending it is plain text.

## Failures, races, cancellation, and security

- Disk full, read-only directories, interrupted atomic writes, corrupt history and missing checkpoints must leave a recoverable source. Report source flush failures before destructive activation.
- Two clients restoring or clearing one session must respect reservation and mutation leases. One client detaching cannot destroy a session another viewer still owns. Reconnect finds the authoritative attachment after postcommit history-delivery failure.
- Clear/resume during an active turn, queued drafts, summary generation, file restoration or provider reset follows an explicit reject/queue/cancel policy. Each outcome preserves the right pending prompt exactly once.
- Continue-all snapshots eligible live sessions and revalidates eligibility at launch. Account reset, session stop, or another client's launch cannot duplicate continuation. Failed acceptance retains recoverable intent.
- Compaction completion from an old session/model revision cannot apply to a new session. Range summaries preserve untouched ranges and valid tool pairs. Partial provider failure cannot publish a misleading complete budget.
- Export destination races, symlink swaps, traversal, existing files and disallowed paths fail without overwriting. Clipboard denial has a truthful create-new file fallback. Sanitize controls in labels/output without corrupting original transcript data.
- File rewind detects external edits and partial restore. Do not report conversation/files restored when one side failed. Provider reset failure is an explicit recovery state.
- Credentials, secret provider metadata and unselected private messages never enter exports, recap logs, diagnostic bundles or idempotency receipts. Summary prompts follow policy-track instruction boundaries.

## Client contracts and acceptance

| Client | Acceptance requirement |
| --- | --- |
| Local TUI | Clear/rename/resume/branch/fork/rewind/compact preserve drafts and correct history. Cancel dialogs leave source unchanged. Copy/block selection uses full retained data |
| Disconnected TUI | Local snapshots only where ownership is local. Cached remote history is labeled and cannot authorize mutations |
| Connected TUI | Wait for authoritative transition outcome, reconcile optimistic presentation, reconnect after publication/history failure, distinguish attach from restore |
| SSH | Session/storage/provider effects run on the owning host. Clipboard/file fallbacks identify displaying-client versus server destinations |
| ACP | Structured lifecycle where negotiated, host command collisions resolved, operation progress/cancel tied to session identity. Unsupported operations remain explicit |
| CLI | Exact ID/title lookup and ambiguity errors, deterministic noninteractive export and restoration semantics, no interactive confirmation bypass |
| Server | Canonical live agent ownership, leases/reservations, stable revisions, durable transition receipts and provider recovery. Multi-viewer tests are mandatory |
| Desktop external | Versioned session/transition/transcript contracts and replay fixtures. External repo must prove live attach, postcommit recovery and transcript fidelity before release |

Production fixtures must cover compacted and rewound sessions, forks, duplicate titles, corrupt/missing history, running/detached sessions, multi-viewer clear, connection loss at each transition stage, disk failure, provider fork/reset failure, unknown token counts, unsupported compaction, model changes mid-summary, cancelled copy/export, and stale snapshots. Compare actual provider request composition for context/summary tests. Inspecting a status line is insufficient.

Use task-owned history and files, `JCODE_HOME`, `JCODE_TEST_SESSION=1`, a private socket and a verified serving binary. Never run synthetic scenarios against shared user history or rewind a real workspace. Source inspection and mocks are necessary but do not replace track 11 representative runtime and all-client acceptance.

## Header policy and extraction ledger

All new/changed code files start with purpose and outbound module/file tree. Reusable/extracted files add inbound users. Follow phase 00's generated/source-of-truth metadata checker, with source manifest, compiler module declarations and reviewed consumers updated in the same change. Stale headers and unowned edges fail checks.

Measured core session extraction decisions below use `crates/` prefixes except root CLI. Detailed per-file counts and source ownership are retained in the [child ledger](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/session-provider-services.md:271). No row is a blanket exemption.

| Existing files | Physical lines | Decision and extraction owner |
| --- | ---: | --- |
| `jcode-base/src/session.rs`, `session/persistence.rs`, `session/render.rs`, `session/crash.rs` | 1804 / 1093 / 743 / 737 | Stored model/title/message cache, rewind intent/journal/checkpoint, visible windows/anchors, crash inventory/recovery separately. Track 02 base ownership |
| `jcode-base/src/compaction.rs`, `jcode-compaction-core/src/lib.rs`, `jcode-session-types/src/lib.rs` | 1814 / 933 / 1170 | State/budget/task/apply/recovery; pair-safe cutoff/token/image algorithms; cohesive message/render/summary DTO families with stable reexports. Track 02 |
| `jcode-storage/src/lib.rs`, `active_pids.rs` | 858 / 550 | Owner paths/durable versus fast persistence and presence markers, phase 00 shared storage lock with track 02 implementation handoff |
| `jcode-app-core/src/agent.rs`, `agent/provider.rs`, `agent/compaction.rs` | 1405 / 918 / 699 | Construction/context installation, route/account/metadata service methods, compaction manual/poll/recovery. Track 02/08 disjoint module exports under one extraction integrator |
| `jcode-app-core/src/server.rs`, `server/client_session.rs`, `client_actions.rs`, `client_state.rs`, `state.rs` | 2192 / 2074 / 1195 / 1441 / 1144 | Startup wiring/types, subscribe/clear/restore/attach, fork/metadata/continue/compact, history projections and ownership helpers. Root track 10 adapter lock, track 02 new services |
| `jcode-tui/src/tui/app/commands_review.rs`, `inline_interactive.rs`, `rewind.rs`, `copy_selection.rs`, `prompt_history.rs`, `conversation_state.rs`, `helpers.rs` | 1155 / 4407 / 522 / 730 / 605 / 980 / 1856 | Reset/fork vs review, picker loading/presence/resume, rewind reconciliation, copy geometry/delivery, history ownership, serving/display state, clipboard/open/terminal launch. Track 10 adapter lock with track 02 contracts |
| `jcode-tui/src/tui/app/remote/reconnect.rs`, `remote/key_handling/key_events.rs` | 1189 / 936 | Attachment resync versus prompt recovery, keymap action families. Track 07/10 transport/input ownership |
| `jcode-protocol/src/lib.rs`, `comm_format.rs` | 1077 / 714 | DTO family/reexport separation and comm-specific formatting kept out of new session service. Track 01/10 serial contract ownership |

Shared command/input/protocol/client-lifecycle files and exact counts are assessed in track 01, provider/config files in track 08, file history in the connected/artifact research. The immediate unreviewed turn/recovery/swarm modules listed in the child report are assigned to track 05/07 and root track 10 for source closure before their edits. Phase 00 inventory catches any newly affected file. Existing small SessionManager/resume/restore/provider reset functions remain cohesive and are not split merely to increase file count.

S-R2 must enumerate every affected transitive file over 500 physical lines, including TUI command/review/rewind/session picker, server session/actions/lifecycle, session persistence/provider restoration, checkpoint storage, compaction/request composition, protocol, CLI/ACP and test helpers. Each needs exact count, cohesive extraction destination, owner, consumers and validation. Make every affected file at most 500 lines where cohesive extraction permits. Do not exempt old god files or hide logic in generated output. An indivisible exceptional fixture needs its own checked reason. Recount including headers after extraction. No S3 while this ledger is incomplete.

## Handoffs and completion gates

S1 is the compiled domain contract and fixture package, not a prose promise. S2 is implemented transactional services, persistence compatibility, typed errors, snapshot/rendering and context/checkpoint recovery with service tests. S3 requires closed research gates, source path evidence, size/header checks, all owned service tests/docs/errors, migration/rollback evidence, operation receipts and descriptor bindings against K2/K3.

Track 09 receives schema/ownership decisions and conflict resolutions. Track 10 receives adapter migration tables and state-machine fixtures. Track 11 receives complete route/failure/race qualification cases with expected storage/provider results. Track 12 receives recovery runbooks, data compatibility/backup policy, external Desktop acceptance and release notes. Essential tests, documentation, error handling and extraction work remain production blockers until completed.

Authoritative comparison references: [sessions](https://code.claude.com/docs/en/sessions#resume-a-running-background-session), [checkpoint limitations](https://code.claude.com/docs/en/checkpointing#limitations), [rewind past clear](https://code.claude.com/docs/en/checkpointing#rewind-past-a-cleared-conversation), [context window](https://code.claude.com/docs/en/context-window), [compaction retention](https://code.claude.com/docs/en/context-window#what-survives-compaction), [autocompact window](https://code.claude.com/docs/en/model-config#set-the-auto-compact-window), [export overwrite change](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21327). These establish comparison contracts, not Jcode runtime results.
