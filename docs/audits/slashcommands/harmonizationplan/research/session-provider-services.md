# Session and provider services evidence

Research date: 2026-11-30. Owner: session/provider child for turtle. Required baseline: `27477f0df78190e50b3f2d737e7c6fec90495321`. `git diff --name-only 005fcbb160 27477f0df7 -- src crates` returned no paths. Source references in the earlier audit therefore retain their line numbers, but several conclusions based on isolated dispatch branches need correction below.

All paths below are relative to `/Users/siavash/Projects/jcode`. This report is source inspection, including complete named functions and their callers/types where described. No provider prompts, daemon calls, credential reads, configuration changes, tests, commits, or runtime acceptance were performed. Existing tests are evidence of intended regression coverage, not a passing result from this investigation. Desktop is a separate repository and its user interface cannot be certified here.

## Conclusions for plans 02 and 08

Reuse the existing SessionManager reservation, Agent reconstruction/reset gates, StoredMessage/RenderedMessage identities, ModelCatalogSnapshot, RouteSelection and account inheritance. Most missing behavior needs shared operations around these existing contracts, not a replacement session database or a second provider registry. Keep presentation in jcode-tui and mutation orchestration in jcode-app-core. Foundational storage/config/provider functions belong in jcode-base or existing leaf crates.

The current code has several materially different meanings of the same command depending on transport. SSH `/resume <id>`, `/config set`, `/fast default`, and daemon transcript text already exist because pre-gate forwarding wins over the later unsupported-command list. `/continue` means continue eligible interrupted live sessions, not resume the latest stored conversation. `/new`, `/clone`, `/copy`, `/export`, and literal `/continue-all` have no built-in parser in the examined registry/dispatch. Do not silently reuse `/reset`, which owns quota-reset review and confirmation.

Current failure semantics are uneven. Context-cap persistence restores its old field on failure. Effort, rename and bookmark operations mutate live state before a fallible save and do not undo those mutations. Model switching persists best-effort and may report success without durable persistence. Connected clear resets client UI after writing the request, before the server has confirmed replacement. A harmonized result must say whether an operation was rejected, applied in memory, durably committed, or applied but incompletely delivered.

## Entry and transport chains

Local submission reaches `crates/jcode-tui/src/tui/app/input.rs:3675` and `:3734`, then `commands_dispatch.rs:229`. The dispatcher uses `slash_command_parser.rs:14` and the registered names from `state_ui_input_helpers.rs`. The scanner ignores URLs, filesystem slashes, quoted strings, escaped characters, inline code and fenced code. Known commands after whitespace can form a sequence. `commands_dispatch.rs:240` splits that sequence and assigns leading prose to the first command's arguments. This matters when introducing argument-bearing aliases. The single handler chain starts at `:274`; exact-token and prefix handlers are mixed, so registration alone does not prove argument semantics.

Connected TUI submission is `remote/key_handling.rs:276`, using PreparedInput rather than a bare string. It checks cloud handoff and attachments, then `/agents`, SSH usage, SSH sessions, SSH runtime aliases, SSH presentation and unsupported commands, before ordinary connected handlers. Unknown slash tokens over SSH go to the remote input path rather than laptop skill/prefix resolution. Backend methods in `crates/jcode-tui/src/tui/backend.rs` create typed `jcode-protocol::Request` values and `backend_protocol_io.rs` sends JSON lines. The daemon match in `crates/jcode-app-core/src/server/client_lifecycle.rs` calls session/provider services; ServerEvent then returns through `remote/server_events.rs` and specialized event handlers. A successful socket write is not a mutation acknowledgement.

`jcode-protocol/src/wire.rs` defines Clear, Split, ResumeSession, ResumeAllSessions, Rewind/Undo/checkpoints, RefreshModels, SetModel, SetRoute, SetReasoningEffort, SetServiceTier, SetCompactionMode, Compact and related history requests. Relevant starts: rewind `:141`, history `:301`, resume `:332`, resume-all `:350`, refresh `:416`, model `:429`, effort `:484`, tier `:493`, compaction `:574`. Response definitions are in `wire/events.rs`. Most native catalog/control events lack a target session ID or operation generation. Turn identity exists separately and must not be mistaken for control-operation identity.

SSH pre-gate behavior is verified by reading `remote/ssh_sessions.rs`, `remote/key_handling_runtime_commands.rs` and `remote/ssh_host.rs` together with their caller. `ssh_sessions::handle_command` accepts `/resume ID`, `/session ID`, bare session listings, `/back`, `/save`, `/unsave`, `/fork`, `/split`, `/btw`, `/transfer`, `/transcript`. Navigation waits for target History, restores history after request error, prevents overlapping navigation and child operations, and refuses switching during a processing turn. A child response triggers resume in the same connection. Its prompt is submitted after normal History replay. The SSH child prompt path carries text only; it calls begin_remote_send with an empty image vector. Acceptance must check attached-image behavior rather than assume parity with the non-SSH fork branch.

The SSH host route forwards `/config`, `/swarm-prompt`, `/log`, `/open`, `/file`, `/restart`, `/reload`, `/rebuild`, `/update`, `/selfdev`, `/fast default` before local fallback rejection. `server/runtime_ssh_host.rs:259` implements validated dotted-key config mutation and `:351` handles config commands. `server/runtime_ssh_sessions.rs:112` handles daemon-owned session inspection. Bare remote transcript renders text; `path` reports a server path. It never opens that path on the laptop. Lists inspect at most the latest 200 snapshot candidates and always include current live state. Earlier audit text that treats the unsupported declarations as the complete connected SSH behavior is incomplete.

Local/disconnected dispatch rejects SSH mutations rather than using laptop state. Presentation commands remain client-local. The early `/agents` handler deserves a route-specific acceptance case because it precedes the SSH runtime route and can shadow that route.

## Session transitions and durable context

### Clear and fresh sessions

Local `/clear` is exact-only at `commands.rs:1691`, calling `commands_review.rs:302 reset_current_session`. It closes/saves the old session best-effort, discards display/provider messages, queued text and images, queued commands, pasted content, pending images, active skill, improve state, diagrams, plan and side panel. It creates a new Session ID, records active model/provider and review defaults, inserts initial context and changes prompt-history ownership. It clears the resumable provider ID. It does not expose named-clear syntax, a `/new` alias, or previous-session rewind navigation.

Connected `/clear` at `remote/key_handling.rs:1195` calls backend clear then immediately clears client transcript/media/queues/UI. `backend.rs:718` only sends Request::Clear. The daemon `client_session.rs:122-372 handle_clear_session` claims a runtime mutation lease, constructs a new Agent using the connection provider template and old working directory, preserves debug/selfdev, claims a new runtime lease and registers the fresh runtime before publishing it. Failures send Error and return the old Arc. Only the requesting connection detaches. Other viewers retain the old canonical runtime, senders, shutdown signals, credentials and swarm membership. Unclaimed source state closes. The replacement gets fresh root membership rather than the old swarm/plan. SessionId, TurnState and Done acknowledge replacement. A failure after request delivery can therefore leave an optimistically blank client while the old server runtime remains authoritative. Do not claim clear rollback is complete.

Agent::clear at `agent/conversation_reset.rs:119` is a third existing building block. It preserves cwd/debug/canary, closes prior concurrency tracking, starts new tracking, resets runtime state and compaction, and marks upstream conversation reset pending. Consolidation must retain the connected multi-viewer semantics rather than call this in place on a shared Arc.

### Resume, shared clients and working directory

Bare `/resume`, `/sessions`, `/session` opens a search-first project-scoped picker at `commands.rs:1659` and `inline_interactive.rs:2478`. Picker loading is off-thread, and reseeding preserves selection/search/scroll. Current-terminal selection `inline_interactive.rs:2899-3027` resolves external ResumeTarget through `import::resolve_resume_target_to_jcode`, checks migration lease before current-session shortcut, blocks cloud attachment with unsent drafts/queues/images, can move an existing window, then suspends prompt history and queues workspace resume. ResumeTarget is pure data in `jcode-session-types/src/lib.rs:20`, covering Jcode, Claude Code, Codex, Pi, OpenCode and Cursor. This session import machinery is distinct from the `/import` config-migration command.

Backend resume `backend.rs:941` revokes old cloud authority, sends ResumeSession and sets has_loaded_history=false so target History replaces rather than appends. Daemon dispatch `client_lifecycle.rs:1977` captures the source Agent's cwd and passes it as working_dir_override. This means a native explicit resume can adopt the current connection directory, not necessarily the target's historical directory. ACP supplies its validated cwd through Subscribe. Treat working directory policy as an explicit contract.

`client_session.rs:1241-2070 handle_resume_session` reserves the target before stale refresh, lookup, construction and publication. It shares a canonical live Arc rather than constructing another runtime. Takeover is restricted by client instance, local-history and allow-takeover facts. For disk restoration it constructs a detached Agent with provider.fork, loads/restores before replacing source, and returns the source Arc on restore error. After publication it transfers connection bookkeeping, event subscriptions, signals and swarm ownership only where safe. History delivery comes after publication. A history/socket error does not roll back a committed switch, and a background save still runs. Restored ModelChanged and plan follow History. MCP discovery resolves against captured resumed cwd without awaiting a busy live Agent lock.

`server/session_manager.rs:1-315` is already the single runtime publication authority. Per-session reservations serialize lookup/restore/publication. Weak owner tombstones prevent removal from allowing a second writer while an old handle remains. Cancellation drops the owned reservation guard. Preserve its lock ordering: acquire reservation before sessions, connections or agent guards.

`agent/session_restore.rs:49-178` loads Session::load_for_resume first, changes cwd/context if requested, closes old tracking only after load succeeds, installs session, binds provider ID and tools, resets runtime queues/cache/interrupt state, restores model, effort, account pins and memory dedup, seeds compaction, records environment and lifecycle hooks, then persists immediately or later. Model restoration in `agent/status.rs:267` heals stale credential routes where possible, but logs failure without rejecting the whole resume. Effort restoration `agent/provider.rs:399` likewise logs setter errors. Thus attached session metadata can retain an unavailable desired model while live provider state differs. UI should show authoritative serving facts and a restoration warning, not infer successful route restore from load success.

`server/subscribe_working_dir.rs` centralizes cwd selection across Agent, swarm and MCP. It rejects a home-directory report when an existing different project is pinned, avoiding inherited-home repinning. `client_session.rs:521` applies or defers it. Do not introduce process-wide chdir into a multi-session daemon.

### Continue all

Connected aliases are `/continue`, `/resumeall`, `/resume-all` at `remote/key_handling.rs:528`. No literal `/continue-all` was found. They send ResumeAllSessions, dispatched at `client_lifecycle.rs:2056` to `client_actions.rs:981-1113`. This iterates eligible live swarm/headed/headless membership, reserves idle live agents, checks owed continuation, creates tracked turns, rechecks eligibility and marks durable recovery intent delivered only after launch acceptance. Busy, complete and ineligible sessions count as skipped. It does not scan every archived session. ResumeAllResult returns counts/names/message to `remote/server_event_handlers.rs:232`. Preserve this cross-session contract under an explicit name if `/continue` gains a different single-session meaning.

### Fork, split, clone and prompt attachments

Local `/fork [prompt]`, `/split` and `/btw <question>` use `commands.rs:1243-1279`. Pending image payloads follow the forked prompt and are restored to parent on launch error. `commands_review.rs:694 clone_session_for_prompt` clones messages, compaction, system prompt/profile, cwd, model/provider/route, subagent model and review toggles, adds a hidden fork notice and saves. It does NOT copy reasoning_effort, context_cap, account pins/failover, or worker model overrides. `:757` stages startup text/images separately and launches the terminal; unavailable terminal launch gives a manual resume command, and a launch error can leave a durable child.

Connected bare fork/split sends Split. Prompt-bearing fork/btw builds PreparedInput carrying images and routes it to the new session. Daemon `client_actions.rs:790-854` uses try_lock so a busy parent forks its last persisted state rather than waiting behind streaming. `server/session_transfer_snapshot.rs:13` loads snapshot+journal as authority and permits an in-memory fallback only for a genuinely missing same-ID snapshot. Corrupt/unreadable data is an error. It clones messages, compaction, prompt/profile, cwd, model/provider/route and AccountInheritance pins/failover, then appends fork notice and saves. It intentionally does not copy upstream provider_session_id. Native account-bound encrypted blocks motivate retaining account pins. Reasoning effort and context cap are still omitted. AccountInheritance in `session_accounts.rs:27` intentionally omits failover-home history. No separate built-in `/clone` exists.

Transfer is distinct: `session_transfer_snapshot.rs:99` creates an empty transcript with generated compaction handoff, clears foreign background wait IDs in copied todos, preserves model/account route and selected modes, saves child then todos then session environment. This is not a multi-file transaction. A later todo write failure can leave a child file.

### Rewind and undo

Local syntax `/rewind`, `/rewind N`, `/rewind undo` is at `commands.rs:1911`; connected parsing is `remote/key_handling/rewind.rs:10`. Bare command opens checkpoints, not merely a numeric list. Wire checkpoint modes distinguish files, conversation and combined restoration. Stored identities and modes live in `jcode-session-types/src/rewind.rs`.

`session/rewind.rs:18` derives numeric targets from the transcript renderer, excluding tool-only rows and notices. A rendered entry can map to the same stored message as another rendered entry. Numeric rewind is inclusive. Assistant picker identities include compacted history and deduplicate by stored message ID. Rewind clears compaction, provider resumable state and model usage turn ID, then writes an intentional replacement rather than an append.

`session/persistence.rs:657 save_rewind` writes a secret rewind-pending file before replacing snapshot and deleting journal. `:21 finish_pending_rewind_unlocked` validates and finishes that intent during load/save, fsyncs directories on Unix, then removes intent. This prevents an old append journal from resurrecting removed future messages after crash. On error `session/rewind.rs:103` restores prior memory only if no durable pending intent or saved file-history boundary proves commit. An error can therefore accompany an installed durable rewind.

`agent/conversation_reset.rs:65-117` resets runtime state after conversation change, installs undo before awaiting provider reset and sets reset_pending before await. Subsequent turns must retry reset before using an old upstream branch. MultiProvider reset in `base/provider/conversation_lifecycle.rs:14` resets every instantiated provider and compatible profile, even inactive slots, and accumulates failures. It avoids lazy provider creation and synchronous locks across awaits. Numeric/assistant undo snapshots are one-step process memory, not durable across restart. Undo restores messages, never old upstream conversation or filesystem state.

`server/client_checkpoint.rs:124-238` rejects processing across peers and active-turn registry using try_lock, rechecks after lock, cancels quota-held continuation after mutation, and publishes actual History before reporting a post-commit cleanup error. This is the right model for new transition results. Local UI reconciliation at `tui/app/rewind.rs:142-278` handles installed changes despite error and keeps provider reset pending. Retained diagrams remain because retained prefix body caches may not re-register them.

### Compaction and context snapshot

Local `/compact` and `/compact mode [status|reactive|proactive|semantic]` are `commands.rs:3238-3359`. Connected request dispatch is `client_lifecycle.rs:2436` -> `client_actions.rs:1115` -> `agent/compaction.rs:54 request_manual_compaction`. Request success means background generation started, not completed or durably saved. Provider supports_compaction gates the operation.

`base/compaction.rs:1204` refuses duplicate pending work, low usage or insufficient history, computes safe_compaction_cutoff to preserve tool call/result pairs, forks provider and launches summary work. `compaction/summary_generation.rs:4` first attempts provider native compact, then text completion fallback. Oversized OpenAI encrypted content falls back to text. Empty or refusal summaries are rejected at `:108`; original context remains. `compaction.rs:1272` only applies completed valid work and rejects a stale cutoff that would remove the healthy tail. Hard compact at `:1571` aborts superseded work before advancing offsets. `reset` at `:248` replaces manager state; there is no explicit Drop abort in this file, so task cancellation during reset needs a measured acceptance case rather than an asserted guarantee.

`agent/compaction.rs:32` polls completion, syncs StoredCompactionState, clears provider resumable ID and cache/tool snapshots, then best-effort persists. Idle upgrade checkpoints refuse an in-flight compaction. Raw transcript remains in Session while compacted_count+summary determine active provider context. `StoredCompactionState` at `jcode-session-types/src/lib.rs:326` contains summary text, optional Arc encrypted content and offsets. Never treat raw session JSON or visible transcript as the exact next upstream request.

Local `/context` is `state_ui.rs:1914`, using client cwd/terminal, todos, remote or local provider hints and local manager stats. SSH `/context` is daemon RuntimeCommand::Context -> `server/runtime_commands.rs:166` -> `agent/prompting.rs:59`. Runtime snapshot includes visible stored messages, context_window, static/dynamic system prompt and effective/current tools, but debug_context explicitly excludes pending memory consumption. It inspects tool state without performing provider inference or freezing a new snapshot. A new shared context service should expose these facts and label pending memory/compaction/transport uncertainty.

## Stored session fields, persistence and sharing

`base/session.rs:72-207` stores ID, parent, generated/custom title, timestamps, StoredMessage vector, system prompt/profile snapshot, usage-turn ID, compaction, provider resumable ID, stable provider key, model, route API method, reasoning effort, account pins/failover/home, context cap, worker/subagent overrides, improve/review modes, canary/debug, cwd/original cwd, short name/status/presence, bookmark, env snapshots, memory injections, replay events and migration epoch. Service tier and transport are not Session fields. Drafts/pasted contents/input images and rewind undo are separate client/runtime state, not guaranteed by transcript persistence.

`StoredMessage` at session-types `:273` preserves immutable ID, role, shared typed content including provider-native and image blocks, display provenance, timestamp, duration and token usage. `RenderedMessage` at `:79` has stored_index for UI mapping. Keep raw content and human transcript projections separate. `base/session.rs:1638` maintains append/full provider-message cache and prefix hashes. Remote clients strip heavyweight transcript at `:1692` and mark a stub, so server History becomes authority.

`session/persistence.rs:689 save_inner` holds process save/shrink locks, finishes pending rewind, refreshes role overrides, checks migration ownership, then chooses snapshot or append journal. Ordinary empty sessions without explicit state need not write a file. save_prepared forces externally attached blank state to disk. Small metadata changes checkpoint; large snapshots journal metadata. `session/journal.rs:10` carries full metadata plus append vectors and explicit compatibility flags such as compaction_unchanged and route_api_method_present. These flags distinguish absent legacy state from an explicit clear. Stub writes preserve unknown compaction rather than erase it. Full checkpoint refuses stripped stubs and accidental empty transcript replacements.

Load at persistence `:431` finishes rewind, reads snapshot, deduplicates message IDs, replays journal while skipping already-folded prefixes, salvages valid glued JSON entries after torn lines, backs up corrupt journal and schedules a clean checkpoint, refreshes role metadata/title, and decays old tool images. Provider tool-pair repair is also present downstream; no extraction should bypass typed content or dedupe. Process shutdown can drain saves so exit does not split snapshot/journal cleanup. `jcode-storage/src/lib.rs:526` distinguishes atomic fast writes without fsync from durable secret writes. Atomicity is not equivalent to power-loss durability.

Title behavior at `session.rs:970`: rename changes custom_title only, not immutable ID/name, generated title, provider handle or save label. Display precedence is custom, legacy bookmark label, generated title, then short name. Save with label also sets custom title. Daemon rename/save at `client_actions.rs:610-754` broadcasts SessionRenamed to viewers and invalidates list cache. Agent mutation `agent/provider.rs:782-807` does not roll back its field if save fails. Local handlers likewise mutate then save. A named-clear extension must title the session being left and complete durable validation before source detachment.

`commands.rs:1505` accepts only `/transcript` and `/transcript path`; local save is best-effort and ignored failure, then raw snapshot path opens. Journal may hold newer content than snapshot. This is storage inspection, not a plain-text export. SSH bare transcript renders daemon messages through existing renderer. There is no inspected built-in slash export/copy. Existing keyboard copy at `copy_selection.rs:341` uses viewport/selected display text, not ordinal assistant response selection. `helpers.rs:460` uses native clipboard first locally, OSC52 first in an SSH process, then local fallback. Reuse client delivery, not daemon clipboard calls.

`session.rs:1264 redacted_for_export` redacts titles, summary text, typed message text/tool JSON and replay content using copy-on-write. `session_redaction.rs` leaves opaque images and encrypted compaction untouched. Other fields such as system_prompt/profile/env snapshots/account routing/cwd are not all removed by that method. It is not a safe allowlist for sharing arbitrary Session JSON. Proposed text export should use an explicit visible/full-history projection, exclude hidden system/profile/env/account metadata, then redact text. Use create_new destination semantics, bounded Unicode output, path/host ownership, and no implicit clipboard success. The existing file-session bridge `harness-api-server/src/translate/session_files.rs:42` rejects absolute/parent traversal and resolves symlink containment for reads, but is not a complete safe export-write transaction.

## Provider controls, discovery and auth scope

Bare `/model` or `/models` opens the picker read-only. Connected `remote/key_handling.rs:609` deliberately avoids I/O on picker open to prevent fallback catalogs racing bootstrap. `/model NAME` sets a model; `/models NAME` is not a matching alias. Connected refresh accepts `/model refresh`, `/models refresh` and refresh-model-list aliases. Local `model_context_commands.rs:4` runs async refresh and publishes a session-tagged ModelRefreshCompleted. Completion `model_context.rs:1800` rejects another session's result. Connected refresh at `provider_control.rs:460` immediately sends Done, performs background fanout, publishes bus update and current catalog on success AND partial failure, then progress/error. This is not request-completion durability.

Model request chain: backend `:1064` -> wire SetModel -> lifecycle `:2088` -> provider_control `:405` -> apply_set_model `:237` -> Agent::set_model `agent/provider.rs:292` -> base provider selection -> provider setter. On success it resets resumable provider state and sends `provider_control_model_events.rs:5` ModelChanged with serving model/provider/credential/account/effort/window. Agent records provider key and route metadata, account pins, selection generation, compaction budget, then persists user choice best-effort. Error response uses previous model. Structured RouteSelection should be preferred where model IDs are ambiguous across provider/account/API method.

Client `remote/server_events/model_changed.rs:5` distinguishes externally published route facts from acknowledgements, checks automatic failover request IDs and exact model/account/credential match, restores waiting PreparedInput on rejection, refreshes capability metadata and context window after success. `server_event_handlers.rs:111` handles disconnect before confirmation by clearing model-switch gate and restoring prompts rather than blindly resending. Manual acknowledgements have weaker ID/session fencing than automatic failover. New shared controls should carry session ID, runtime generation and mutation revision.

Bare `/effort` lists provider-specific levels. Local `model_context_commands.rs:91` uses provider.available_efforts and setter. Connected `key_handling.rs:713-766` stages an optimistic level only if advertised, remembers old state and restores on send or response failure. Server `provider_control.rs:600` queues behind Agent if busy; effort can switch a sibling model and returns both. `agent/provider.rs:706` writes provider effort/model, budget, runtime selection and side table, then save_prepared. Save failure leaves new live state even though client restores old hint. This needs an applied-but-unsaved result or actual transaction compensation.

Bare `/fast` and `status` report configured state; they do not toggle. `on` maps priority, `ultra|ultrafast` maps ultrafast, `off` clears via provider setter. `/fast default [on|off|status]` owns the saved OpenAI default separately from this-session tier. Connected non-SSH default on/off saves client preference then requests session tier, so the two writes can diverge on failure. SSH routes default to host. `provider_control.rs:680` applies via captured provider handle during streaming where possible; otherwise emits pending=true and defers. It affects the next upstream request, not an accepted request. ServiceTierChanged reports pending/failure/configured tier, while later provider telemetry confirms actual tier. Unsupported providers must return their existing trait error. Do not invent Anthropic fast pricing or provider-specific premium semantics from this generic command.

`jcode-provider-core/src/lib.rs` already defines supports_compaction, uses_jcode_compaction, available_efforts, service-tier and reset/refresh hooks. Its default refresh delegates prefetch and summarizes difference, so each actual backend must be audited for live discovery rather than treating every trait implementation as an API guarantee.

`base/provider/catalog_refresh.rs` is shared fanout across Anthropic/OpenAI/OpenRouter/Copilot/Antigravity/Gemini/Cursor/Claude Code/Bedrock and named compatible profiles. Force calls refresh_model_catalog; normal calls prefetch_models. Optional inactive errors log, active errors return, all successful partial data remains. Route memo invalidates even on active failure. Do not add provider registration from personal config.

`base/provider/model_catalog_service.rs` is an existing account-scoped service. It owns model sets, fetched/observed/attempt times, in-flight marker, runtime-unavailable TTL and revision. Empty replacement does not clear last good set. Hydration subtracts disk age from freshness. Forced refresh `:259` bypasses freshness/retry throttles but coalesces same-scope in-flight work; abandoned markers expire after five minutes. Revision is currently a local catalog fact, not a complete operation generation for client delivery.

Actual discovery in `provider/models_catalog.rs`: Anthropic GET https://api.anthropic.com/v1/models, version 2023-06-01, limit=1000, after_id pagination until has_more=false, parses data IDs and max_input_tokens only. It does not ingest the newly documented capability objects or lifecycle. ChatGPT OAuth uses https://chatgpt.com/backend-api/codex/models?client_version=1.0.0 with its observed schema, including reasoning efforts and service tiers. This endpoint is implementation evidence, not an asserted supported public provider API. Platform API key uses resolved API base + /models and data[].id, without context metadata. Each request has 30-second timeout.

OpenAI runtime `openai_catalog_prefetch.rs` picks endpoint by resolved credential shape, retries OAuth auth rejection with token refresh, captures credential identity/account/scope and discards results if account or identity changed before installation. Anthropic runtime `catalog.rs:40` refreshes both configured API/OAuth routes independently and avoids sending custom gateway keys to official discovery. It preserves last good cache on failure. Native scope keys at `models/model_catalog_state.rs:36` distinguish OAuth account label and API-key fingerprint. The shown native API-key scope function does not include endpoint in its key, even though requests honor API-base override. Endpoint changes with the same key therefore require an explicit cache isolation acceptance case. Compatible-profile endpoint scoping should be traced separately before claiming all catalogs are endpoint-safe.

Auth changes are process-wide fanout plus session-local selection. `provider_control.rs:98` and `provider_control/deferred_operations.rs` collect unique template/current/session providers without holding all busy Agents, defer busy refreshes, publish model updates, and use auth refresh generations. Automatic post-login model application checks whether a user made a newer manual selection and does not overwrite it. Deferred ordinary model/effort operations capture Agent Arc with no explicit target identity; context-cap `provider_control.rs:557` does check captured session ID after lock. Pin, default account, failover toggle and process-global auth refresh are separate scopes. Keep them separate in UI/help and persistence.

`/usage [provider]` at `commands.rs:3487` sets a display filter, shows loading and calls `misc_ui.rs:142 request_usage_report`. One in-flight boolean deduplicates progressive fetch_all_provider_usage callbacks and final global bus report. It is an account/provider quota report, separate from current session token totals, API-key spend, model pricing or hosted subscription. Jobs are not visibly session/account-generation tagged in this caller. Failure to construct the fallback runtime can leave refreshing true. SSH usage is claimed before ordinary local report path. Provider fetch code is `base/usage/provider_fetch.rs`, with per-account OAuth, API and hosted report implementations. No universal public quota API was established.

`/config` local handler `commands.rs:3376` shows effective cached config. init/create makes default file. edit invokes parsed EDITOR command and says restart; other args are usage errors. `config/config_file.rs:25` distinguishes lenient load, strict load, and raw on-disk load_for_update without env overrides. Most setters use read-modify-write then `save`, which directly std::fs::write's TOML and invalidates process caches. It is not cross-process serialized or atomic. `set_agent_model_default :116` already locks a stable sibling config.toml.lock, strict-loads raw config, writes/syncs a NamedTempFile and persists atomically while preserving file permissions. SSH config_set validates known dotted keys and preserves unknown TOML tables, atomically replaces via owner-only temp and rejects symlink destination, but does not lock read-modify-write. Unify these into one shared config transaction rather than duplicate another writer. Current colors persist uses lenient Config::load with env overrides and can bake transient settings or default over a malformed config, despite its comment claiming concurrent safety.

## ACP, CLI, harness and version skew

ACP `src/cli/acp.rs:512` dispatches initialize, session/new, load, resume, prompt, cancel, close, set_config_option and compatibility model/effort methods. Unknown methods return JSON-RPC method-not-found. It is not the complete TUI slash interpreter. `:984` creates daemon connection then Subscribe with validated cwd, explicit capability flags and no takeover. Existing attach `:1086` uses target_session_id on Subscribe, not a separate initial ResumeSession. session/load replays History while session/resume does not. Both return configuration state. It advertises only model/models/effort commands in `acp/session_configuration.rs:115`.

ACP model config selects stable hashed route identity from model/runtime key/api method/provider label, emits SetRoute, rejects unknown expired jcode-route IDs, and falls back to SetModel for raw model strings. Effort options are inferred from provider/model and omit TUI swarm sentinel. `acp.rs:803` rejects config during prompt_running, sends typed request, waits for matching model/effort acknowledgement and returns full configOptions plus update. It does not yet expose fast/context cap/compaction via standard config options. The authoritative ACP spec permits changing config while generating; current code's busy restriction is an intentional implementation limitation, not protocol necessity. Check prompt/config race between atomic busy read and prompt start if extending it.

CLI direct execution at `src/cli/commands.rs:2665` constructs Registry and Agent and restores requested session, while connected run has separate request/event behavior. CLI `--resume` is not evidence of a slash argument parser. Keep runtime command and harness translation research with the workflow owner. `harness-api-server/src/runtime_command_compat_tests.rs` includes tests for timed-out hello refresh, old capability snapshots, safely unsupported old daemons and probe failures without replaying mutations. These tests were inspected as names/contracts only. New session/provider commands need the same no-replay handling for version skew, not a client-side filesystem fallback.

## Dependency ground truth and reusable extraction proposal

Current production direction is root/CLI -> jcode-tui -> jcode-app-core -> jcode-base -> leaf crates. app-core re-exports base, TUI re-exports app-core. Base and app-core deliberately do not depend on TUI. Protocol depends on config/message/plan/provider-core/session/selfdev/side-panel/applet/batch types and serde. Session-types depends on message-types, chrono, memchr and serde. Base owns Session behavior/storage but depends on session-types, protocol, provider-core, config-types, storage and compaction-core. Provider runtime crates are downstream of base and are installed from root. Base must not gain a dependency on provider-openai-runtime or provider-anthropic-runtime, which already depend on base. Dependency evidence is in each Cargo.toml and app-core/src/lib.rs:1-20.

The following are proposed modules, not code already present. Each target physical source file should be approximately 150-400 lines and no more than 500 where practical. Keep tests in separate cohesive files. Review any remaining >500-line file touched by the work. Do not mechanically move 1,000 lines behind a module name.

### Session operation service

Purpose: validate and execute clear/rename/bookmark/resume/fork requests with explicit target/runtime identity, durability result and inheritance policy. Preserve SessionManager as publication authority.

Outbound file tree:

```text
jcode-app-core/src/session_ops/
  mod.rs                 # public operation/result facade, <=200
  target.rs              # target/runtime guards and lease acquisition, <=300
  transition.rs          # prepare/commit/detach boundaries, <=400
  fork.rs                # snapshot authority and explicit inheritance, <=350
  metadata.rs            # title/bookmark persistence and notices, <=250
  errors.rs              # rejected/applied/committed/delivery result, <=180
```

Outbound dependencies: existing Agent, SessionManager, base Session, session_accounts::AccountInheritance, session_env and typed protocol facts through adapters. Inbound consumers: server/client_session clear+resume, client_actions split+metadata, runtime SSH session commands, root CLI session actions and future harness adapters. TUI calls wire operations and may reuse pure validation DTOs, never import server-private maps. Resume registration/swarm transfer stays in app-core, not base.

### Transcript projection and export

Purpose: share raw-to-visible transcript projection, assistant response/block selection and allowlisted sharing format while keeping disk/clipboard delivery separate.

Outbound file tree:

```text
jcode-base/src/session/transcript/
  mod.rs                 # projection request/result, <=150
  visible.rs             # RenderedMessage-based history windows, <=300
  response.rs            # assistant ordinal/block extraction, <=300
  sharing.rs             # allowlist and text redaction, <=300
jcode-tui/src/tui/app/transcript_delivery/
  mod.rs                 # command presentation, <=180
  clipboard.rs           # existing clipboard helper adapter, <=150
  file.rs                # create-new local destination/result, <=250
```

Outbound dependencies: session-types/message-types and existing render/redaction functions; file policy through storage/core with explicit create_new semantics. Inbound consumers: daemon transcript read/export, local TUI `/copy` and `/export`, CLI export, harness text route. Never make base depend on TUI DisplayMessage or clipboard. If splitting into a leaf crate, move pure DTO/projection logic only after removing Session/base dependencies, otherwise a base->new->base cycle results.

### Context and compaction state

Purpose: report exact static request ingredients and manage summary task lifecycle without conflating full transcript, active provider tail and visible chat.

Outbound file tree:

```text
jcode-base/src/compaction/
  state.rs               # active summary, offsets, persisted state, <=400
  budget.rs              # provider/global/session ceilings, <=350
  task.rs                # owned task cancellation and stale completion, <=400
  apply.rs               # validation and safe cutoff commit, <=400
  recovery.rs            # hard compact and oversized opaque fallback, <=350
jcode-app-core/src/agent/context_snapshot.rs  # prompt/tools/memory facts, <=300
```

Outbound dependencies: existing compaction-core tool-pair/cutoff and summary types, Provider trait, Session persistence DTOs, runtime_activity/bus adapters. Inbound consumers: Agent turn/restore/manual compact, server controls, CLI/ACP inspection adapters and local TUI state projection. Task generation must be invalidated on rewind/reset/model/account changes where result applicability changes. Existing core algorithms should not be copied into TUI.

### Provider control service

Purpose: validate structured route/effort/speed/context changes and return canonical live plus durable state with operation identity.

Outbound file tree:

```text
jcode-app-core/src/provider_ops/
  mod.rs                 # facade/result, <=180
  identity.rs            # session/runtime/selection revisions, <=250
  route.rs               # set-model and SetRoute orchestration, <=350
  effort.rs              # model-dependent level and persistence, <=250
  speed.rs               # next-request tiers and capability checks, <=250
  auth_refresh.rs        # existing generation/manual-choice fencing, <=400
  publication.rs         # shared state snapshot and peer fanout, <=250
```

Outbound dependencies: Agent/provider handles, provider-core ModelCatalogSnapshot/RouteSelection, base config/session/account services, bus/protocol adapters. Inbound consumers: native daemon lifecycle, runtime commands, ACP set_config_option, harness controls and CLI. Scope generations must distinguish user selection, auth refresh, account change and session switch. Keep protocol presentation mapping outside core mutation functions.

### Model catalog service refinement

Purpose: reuse account-scoped last-good state and force/prefetch semantics with endpoint identity and versioned publication.

Outbound file tree:

```text
jcode-base/src/provider/catalog/
  scope.rs               # endpoint+credential-route+account fingerprint, <=250
  state.rs               # existing ModelCatalogService, <=400
  refresh.rs             # shared fanout and refresh ownership, <=350
  persistence.rs         # scoped cache schema/hydration, <=300
  parse_anthropic.rs     # actual API schema/capabilities, <=250
  parse_openai.rs        # platform vs observed Codex schema, <=350
```

Outbound dependencies: provider-core route/catalog types, storage/config/auth abstractions already in base. Runtime HTTP executors remain downstream and call base through existing public hooks. Inbound consumers: OpenAI/Anthropic and other runtime prefetch, server refresh and long-lived catalog bus, TUI/ACP via snapshots. A new independent catalog crate can only depend on leaf types and supplied persistence/HTTP interfaces, not base while base depends on it.

### Config transaction

Purpose: one strict read-modify-write implementation with stable process lock, typed validation, atomic replacement and cache invalidation.

Outbound file tree:

```text
jcode-base/src/config/
  transaction.rs         # stable sibling lock and atomic commit, <=300
  patch.rs               # typed dotted-key/schema mutations, <=300
  preferences.rs         # thin known preference operations, <=400
  scope.rs               # local/global/host/env precedence, <=200
```

Outbound dependencies: Config/config-types, storage/core file permissions, toml and tempfile. Inbound consumers: all Config setters, global role defaults, SSH config_set, palette save, effort/fast defaults, CLI settings. Preserve unknown tables where possible and never bake env overrides. Readers need a revision/invalidation event across clients, not only process-local cache reset. File lock must remain a stable sibling across rename.

### Client control presentation

Purpose: adapt one canonical operation state to picker/report UI while preserving drafts, images and transport ownership.

Outbound file tree:

```text
jcode-tui/src/tui/app/controls/
  session.rs             # command parse and transition drafts, <=400
  provider.rs            # model/effort/speed command UI, <=400
  pending.rs             # request/session/generation correlations, <=300
  reports.rs             # config/context/usage view models, <=300
  transport.rs           # local/daemon/SSH capabilities, <=300
```

Outbound dependencies: existing backend/protocol, workspace/prompt-history, pure types and rendering widgets. Inbound consumers: connected submission, local/disconnected dispatch, picker/dialog actions, keyboard shortcuts. Preserve PreparedInput and image markers. Missing remote capability must produce an explicit unsupported result without silently touching laptop paths.

## Physical >500-line extraction review

Counts below are physical `wc -l` at the required baseline, not logical symbol sizes. These are the inspected central path files and immediate ownership modules. Some contain embedded tests, which should be separated by topic, not counted as evidence of a large production function.

| Existing file | Lines | Cohesive owner/extraction |
| --- | ---: | --- |
| base/session.rs | 1804 | session stored model/startup conversion, identity/title, message cache, replay append |
| base/session/persistence.rs | 1093 | rewind intent, journal replay/repair, save/checkpoint, startup projections |
| base/session/render.rs | 743 | visible rows, compacted windows, tool/image anchors |
| base/session/crash.rs | 737 | presence/crash inventory and batch recovery, keep out of normal transition service |
| base/compaction.rs | 1814 | state, budgets, task lifecycle, application, emergency recovery |
| compaction-core/src/lib.rs | 933 | summary DTO, cutoff/tool pairs, token accounting, image decay |
| session-types/src/lib.rs | 1170 | stored message/content metadata, rendering DTO, compaction DTO, context helpers |
| base/config.rs | 1221 | effective config cache, typed defaults and migrations |
| base/config/config_file.rs | 1105 | transaction, preferences, trust, launch migration |
| base/config/env_overrides.rs | 996 | provider/display/runtime override families |
| base/config/default_file.rs | 1167 | templates and default-file tests |
| base/provider/mod.rs | 3112 | runtime factory/registration, trait implementation dispatch, capabilities, catalog orchestration |
| base/provider/models.rs | 1255 | pure model naming/ranking, runtime availability, metadata reads |
| base/provider/models_catalog.rs | 530 | Anthropic/OpenAI schema parsing vs endpoint requests |
| base/provider/models/model_catalog_state.rs | 697 | scope identity, cache persistence, hydration, runtime exclusions |
| base/provider/multi_provider.rs | 746 | per-slot runtime state and clone/fork lifecycle |
| base/provider/catalog_routes.rs | 1148 | route builders by backend/credential family |
| base/provider/selection.rs | 1007 | model alias resolution vs actual route mutation |
| base/provider/startup.rs | 750 | configured registration and startup activation |
| base/provider/account_failover.rs | 587 | account candidate selection and retry transition |
| base/provider/pricing.rs | 590 | cost metadata, isolate from mutation control |
| base/provider/chatgpt_web.rs | 1358 | browser catalog/schema and runtime state |
| base/provider/chatgpt_web_instance.rs | 1403 | account-scoped browser lifecycle |
| base/provider/image_clamp.rs | 937 | payload/image limits independent of command parsing |
| base/provider_catalog.rs | 1251 | configured profiles, credentials resolution, model ranking |
| base/usage.rs | 990 | provider report fanout versus formatting and aggregate access |
| base/usage/provider_fetch.rs | 1014 | one provider/account HTTP quota fetch per module |
| base/usage/model.rs | 621 | report model separate from rendering |
| base/usage/disk_cache.rs | 1000 | quota cache ownership and persistence |
| base/usage/api_keys.rs | 768 | API-key report semantics |
| base/usage/cache.rs | 1148 | account scoped invalidation and memo state |
| base/usage/accessors.rs | 883 | read projections grouped by quota family |
| storage/src/lib.rs | 858 | paths, owner permissions, atomic durable/fast writes |
| storage/src/active_pids.rs | 550 | presence markers and liveness |
| app-core/agent.rs | 1405 | construction/runtime fields and session context installation |
| app-core/agent/provider.rs | 918 | route controls, effort, account restore, metadata operations |
| app-core/agent/compaction.rs | 699 | manual/poll lifecycle vs error/image recovery |
| app-core/server.rs | 2192 | startup wiring/state types separate from live workflows |
| app-core/server/client_lifecycle.rs | 3865 | dispatch groups, connection events, request validation |
| app-core/server/client_session.rs | 2074 | subscribe, clear, live attachment, disk restore and source detach |
| app-core/server/client_actions.rs | 1195 | fork/transfer, metadata, continue-all, compact, subagent |
| app-core/server/provider_control.rs | 1665 | route, effort, speed, catalog, auth/account refresh |
| app-core/server/client_state.rs | 1441 | history snapshot generation, delta, model metadata |
| app-core/server/runtime_commands.rs | 1152 | typed command adapters by service; tests separate |
| app-core/server/runtime_ssh_host.rs | 652 | host config/view and maintenance adapters; tests separate |
| app-core/server/runtime_ssh_accounts.rs | 681 | host account list/usage/change adapters |
| app-core/server/client_lightweight_control.rs | 1186 | capability-gated fast controls separated by domain |
| app-core/server/state.rs | 1144 | state DTOs and ownership helpers |
| protocol/src/wire.rs | 1087 | session/provider/runtime requests with compatibility serde |
| protocol/src/wire/events.rs | 1207 | session/provider/turn response groups |
| protocol/src/lib.rs | 1077 | shared DTO domains and tests |
| protocol/src/comm_format.rs | 714 | comm-specific formatting, not a session dependency to import anew |
| tui/app/commands.rs | 3614 | session/config/display/keymap commands separate from prompts and workflow |
| tui/app/commands_review.rs | 1155 | reset/fork construction versus review launch |
| tui/app/commands_dispatch.rs | 626 | parser sequence, local and SSH adapters, tests separate |
| tui/app/state_ui_input_helpers.rs | 1792 | command registry, completion builders and tests |
| tui/app/state_ui.rs | 2182 | info/context reports versus focus/UI state |
| tui/app/model_context.rs | 1844 | serving facts, picker/catalog, budgets and response reconciliation |
| tui/app/inline_interactive.rs | 4407 | picker load/presence, resume actions, other overlays |
| tui/app/rewind.rs | 522 | local rewind, remote result correlation and UI editor refill |
| tui/app/copy_selection.rs | 730 | viewport geometry versus copy delivery/selection keys |
| tui/app/prompt_history.rs | 605 | draft ownership, per-session history and persistence |
| tui/app/conversation_state.rs | 980 | provider/display state synchronization |
| tui/app/helpers.rs | 1856 | clipboard, file opener, terminal launcher independent modules |
| tui/app/input.rs | 4132 | submission parser/media/queue and input event handlers |
| tui/app/remote.rs | 2057 | connected event loop and input routing |
| tui/app/remote/key_handling.rs | 2065 | session/provider/control command groups |
| tui/app/remote/key_handling/key_events.rs | 936 | keymap actions by concern |
| tui/app/remote/input_dispatch.rs | 1125 | PreparedInput delivery, retry staging, new-session routing |
| tui/app/remote/reconnect.rs | 1189 | attachment resync versus retry/prompt recovery |
| tui/app/remote/server_events.rs | 3499 | history, catalog/provider controls, turn events |
| tui/backend.rs | 1538 | thin protocol methods by service family |
| src/cli/acp.rs | 2139 | JSON-RPC runtime, session attach, prompt loop, event mapper |
| src/cli/commands.rs | 3482 | direct run, connected run and unrelated command families |
| provider-openai-runtime/src/lib.rs | 1534 | runtime construction/credential state versus capability methods |
| provider-openai-runtime/src/openai_provider_impl.rs | 1403 | Provider trait implementation by lifecycle/request/catalog concerns |
| provider-openai-runtime/src/openai_stream_runtime.rs | 2082 | transport retry/stream lifecycle, owned by runtime workflow follow-up |
| provider-openai-runtime/src/chatgpt_web.rs | 1756 | browser request mapping and session lifecycle |
| provider-openai-runtime/src/openai_websocket_prewarm.rs | 705 | independent warm connection lifecycle |
| provider-anthropic-runtime/src/lib.rs | 2807 | request setup, account/credential state and streaming traits |

Immediate transitive server/agent files over 500 that were located and counted but NOT fully behavior-reviewed here: agent/turn_execution.rs 1705, turn_loops.rs 1623, response_recovery.rs 1165, turn_streaming_mpsc.rs 2119, interrupts.rs 637; server/group_transfer.rs 799, usage_limit_resume.rs 1229, background_tasks.rs 1068, reload_recovery.rs 690, client_disconnect_cleanup.rs 513, util.rs 1177, jade_relay.rs 1339, comm_plan.rs 772, swarm.rs 2303, comm_control.rs 2323, comm_session.rs 1256, live_turn.rs 921, reload.rs 680, reload_state.rs 970, swarm_persistence.rs 762, credential_watch.rs 637, socket.rs 562, client_comm_message.rs 579, comm_sync.rs 571, client_processing.rs 987, turn_failover.rs 645, swarm_todo_link.rs 998. Runtime/swarm owner should assign extraction by publication, cancellation, recovery, task and event delivery concerns. Broad family enumeration is not a proven exhaustive dynamic transitive call graph. Do not claim these functions were fully reviewed merely from the counts.

## Native presentation, diagnostics and privacy follow-up for 08

`commands.rs:800 handle_keys_command` accepts `/keys` and `/keybindings`, refresh/rescan/reload requests actual keymap rescan/save, otherwise cached snapshot. It combines configured keybindings with setup_hints keymap conflict report. `/provider-test-coverage` and `/model-status` open the model coverage panel; this is diagnostic/test evidence, not live account availability. Exact provider coverage argument behavior is outside this bounded follow-up.

Display changes reuse existing controls. `commands.rs:3100-3216` alignment reports saved/current defaults, applies App::set_centered then persists and explicitly reports session-applied/save-failed. Thinking aliases `/reasoning`, `/thinking`, `/thinking-display` support off/full/current, distinct from `/effort`. Compact notifications `:2688`, tool-call details, agentgrep output and LaTex commands persist typed preferences. They claim immediate behavior through config invalidation. Thinking/compact failure messages claim session application even though those shown handlers do not install an independent session field before failed save, so acceptance must verify the failure path. Bare display commands report status, not toggle, except separate observe controls. SSH routes presentation commands locally.

`commands_colors.rs:21` supports palette listing/harmony/export/generate/set/reset. `:187` validates a role and hex value. `:249` Config::load -> patch -> save -> theme_detect::init_palette applies live. This writer is not concurrency-safe despite its comment, and lenient load/env overrides make it a priority client of the shared config transaction. `/theme` is in SSH unsupported declarations but no native handler was found in the examined TUI command handlers. Use existing `/colors` and configured theme detection rather than invent a working theme picker.

`theme_detect.rs:60` resolves explicit/auto theme, installs jcode-tui-style ThemeMode and palette. It prewarms/caches non-answering terminal detection to avoid repeated timeout. `jcode-tui-style/src/palette.rs` centralizes role colors, and theme_mode.rs adapts foreground/background and honors explicit choices. TUI rendering uses display-cell width utilities `tui/ui/display_width.rs`, not character counts. The info widget owns the usage renderer `info_widget_usage.rs:290 render_inline_limit_bar`, `:316 render_labeled_bar`, `:349 LimitBar::render`. It shares left/used convention, colors, label/countdown columns and narrow-width fallback. `info_widget_dock.rs:204` reuses it, and test `:420 context_row_uses_the_shared_limit_bar` pins reuse. Keep this renderer canonical for new status/usage views. It currently lives in TUI, so a reusable renderer extraction should move the implementation downward to an appropriate TUI render crate, with old entry points re-exported, not make base depend on it.

`terminal_setup_command.rs:14` exact `/terminal-setup` checks modified Enter reporting, diagnoses terminal/tmux, resolves home and delegates terminal_setup::apply. It does not run on arbitrary args. `terminal_setup.rs` supports Terminal.app remapping, tmux extended keys and WezTerm opt-in with distinct activation/restart notes. It may edit terminal config, so this investigation did not exercise it. Tests in `app/tests/terminal_setup_command.rs` include PTY CSI-u decoding at :120, bare CR :142, Shift+Enter newline :160, dispatch :188 and hint behavior :246. No current pass claimed.

`commands.rs:3507 handle_feedback_command` requires text and calls telemetry::record_feedback then says recorded. `jcode-telemetry-core/src/lib.rs:806` returns early when telemetry disabled, sanitizes feedback and sends FeedbackEvent in background. Thus UI success does not prove delivery and can even mean disabled telemetry. Do not merge it with support email or hosted account consent. `support.rs:152` constructs a mailto draft and falls back to printing its contents. It does not send email. Diagnostics at :98 contain version/hash/OS/arch/provider/model, optional subscription identity and telemetry ID, and latest error truncated to 500 chars. SSH explicitly omits laptop identity and labels remote runtime. Latest error is not visibly secret-redacted in this function, so sharing acceptance must include token-like error text.

`commands.rs:3530 handle_telemetry_command` reads/writes six categories content, usage, crashes, features, cost, accounts and reports env opt-out. `jcode-telemetry-core/src/categories.rs:153` persists category markers; all off also sets master opt-out. Payload delivery checks categories, with opt-out notice permitted. Onboarding `onboarding_flow.rs:79-123` uses the same category array and setter. `onboarding_flow_control.rs:570-677` handles explicit selection and summary return, while simulation comments state rehearsal choices are not saved. Do not label this complete privacy settings: external hosted privacy/account data controls belong to commerce research, and transport/privacy data retention needs separate evidence.

Presentation extraction review counts: info_widget.rs 2272, info_widget_usage.rs 732, terminal_setup.rs 534, keybind.rs 840, palette.rs 900, theme_mode.rs 615, color.rs 630, onboarding_flow.rs 759, onboarding_flow_control.rs 1868, onboarding_graph.rs 920. Existing small owners should remain intact: commands_colors.rs 304, terminal_setup_command.rs 75, support.rs 270, theme_detect.rs 444. Proposed `tui/app/presentation_commands/{display,keymap,diagnostics}.rs` should each remain <=400 lines and depend outward on Config transaction, setup_hints and existing render DTOs. Inbound consumers are local/SSH presentation dispatch and shortcut actions. Proposed `jcode-tui-render/src/limit_bar/{model,render}.rs` should own bar layout and theme color inputs, each <=300 lines, with inbound consumers info_widget, dock and usage overlay. Proposed onboarding extraction separates graph/state, telemetry settings, input transitions and render projection, each <=400 lines, keeping graph edge vocabulary in its existing owner and no dependency back from app-core to TUI.

## Additional 08 evidence: diff, voice, analytics and absent commands

`commands.rs:881 handle_diff_command` changes display mode. Bare/cycle/next cycles, status reports, explicit aliases parse to off/inline/full-inline/file. `:872 apply_diff_mode` changes App.diff_mode and drops pane focus when hidden. It does not apply a patch or persist a preference. `tui/ui_diff.rs:160` generates display lines from tool input old/new content, `:258` parses unified output, and `:380` tints spans. Existing tests at :412-548 preserve indentation, trailing spaces, blank lines, file boundaries and line numbers. Actual filesystem application belongs to edit/write/apply_patch tools and file-history capture, not `/diff`. A review/apply UI would be a new service and should use those mutation APIs rather than parse displayed diff text back into changes.

`commands.rs:2627` supports voice history and bare `/voice` toggles built-in recording; arbitrary voice args report usage. External `/dictate`/dictation routes use `app/dictation.rs:53`: read configured command, start a detached shell with captured output, stamp dictation request ID and target session, and stop via process-group SIGINT on Unix. `:234` polls exit, sends SIGINT on timeout and escalates after three seconds. `:302` publishes completion/failure. `:202 owns_dictation_event` requires both request ID and target session to match; local.rs:343 and remote.rs:957 reject unrelated bus events. The handler buffers stdout/stderr and parses transcript lines while removing ANSI/status chatter. No dictation process was launched here.

Built-in voice is a separate client-only jcode-voice capability. `voice_input.rs:145` requires Nari configuration, uses native capture or configured/detected recorder, opens capture/handshake in background and wakes the UI. :197 stops to transcribe, :209 cancels, :229 drains levels/live/final events and rechecks after worker completion. `remote/input_dispatch.rs:689` applies external insert/append/replace/send modes. Built-in voice :714-790 stashes draft text, cursor, paste data, pending images, image markers and undo state, wraps transcription as its own prompt and restores the draft only if submission consumed the temporary composer. Local and remote send have separate adapters. A rejected temporary voice submission intentionally remains in the composer instead of silently overwriting it, so full draft recovery on that branch needs acceptance. Continuous/background voice is present under jcode-voice but not fully reviewed in this bounded follow-up. No new provider-independent speech API is implied.

`app/productivity.rs:14` accepts `/productivity`, `/wrapped`, `/stats`, `/productivity report`, runs generation off-thread, returns a session-tagged bus event, then writes assistant report, copies image and opens viewer with truthful per-delivery fallback. A completion for another session returns before clearing productivity_refreshing, so switch-during-generation needs coverage. SSH `/productivity|/wrapped` forwards runtime commands before local handling. `jcode-productivity-core/src/lib.rs:33` already separates compute_report, Markdown, PNG and SVG renderers. It depends only on storage, serde/chrono/rayon and image renderer libraries, not base or TUI. Its scan.rs:59 fingerprints snapshot JSON by length+mtime and :241 parses RawSession directly. It does not call Session::load or replay append journals, so recent journal-only turns and metadata can be absent even when snapshot fingerprint remains unchanged. Do not reuse this as exact billing or complete live-session usage attribution without fixing journal-aware summaries.

ConversationSearchTool `app-core/src/tool/conversation_search.rs:83` combines compaction stats and Session::load-backed full messages. Its stats report is not a category attribution report. Session search has filtered historical lookup and is 1968 lines, but was not fully re-reviewed here. Exact-name searches in current TUI registry/handlers, CLI and app-core tools found no advisor, brief, explain-usage, insights or wellbeing command implementation. This is bounded absence, not a claim about arbitrary installed user skills. Existing provider simple completion, subagent/review launch, model routes, conversation search and productivity report are reusable ingredients only. An advisor consult-tool lifecycle with secondary routing/budget/output injection would be new. Brief output protocol would be new. Explain-usage/insights category and friction analysis would be new projections over journal-aware session data. Wellbeing reminders would be a new opt-in client scheduler with persistence/dismiss/snooze policy, not a hidden existing capability.

`state_ui.rs:1735` renders `/version` with client build metadata, local/connected mode, server label/version and update mismatch hints. Unknown server version stays explicit until History. `/changelog` at :1780 opens the changelog view. Keep client/server version facts separate and avoid deriving protocol compatibility merely from semantic version labels.

Additional physical seams: ui_diff.rs 548, dictation.rs 549, voice_input.rs 569, jcode-voice/src/lib.rs 998, dictation.rs 690, streaming_capture.rs 641, nari.rs 1131, conversation_search.rs 502, session_search.rs 1968. Productivity owners are already practical sizes: lib.rs 82, scan.rs 369, aggregate.rs 343, dashboard.rs 491, markdown.rs 188, model.rs 134, tests.rs 114. Keep these leaf boundaries and add journal-aware input through supplied session summaries to avoid a productivity-core -> base -> productivity-core cycle.

Proposed voice extraction purpose: isolate capture/process ownership from composer delivery. Outbound tree `tui/app/voice/{capture.rs,external_process.rs,composer.rs,event_identity.rs}`, each <=350 lines, calls existing jcode-voice, platform process helpers and PreparedInput. Inbound consumers are local/remote key and bus handlers, voice/dictate commands and shortcuts. Proposed diff extraction purpose: separate parsed diff model from display mode controls. Outbound tree `tui/ui/diff/{parse.rs,tool_input.rs,render.rs}`, each <=300 lines, depends on typed ToolCall and style/render types, with inbound consumers tool cards, diff pane and replay renderer. Proposed analytics service purpose: produce journal-aware scoped summaries and optional attribution with explicit unknowns. Outbound tree `base/session/analytics/{summary.rs,scope.rs,attribution.rs}`, each <=350 lines, depends on Session/StoredTokenUsage/typed content and feeds productivity-core via pure SessionSummary DTO input. Inbound consumers are CLI/daemon reports, productivity and future explain-usage/insights commands. Advisor, brief and wellbeing remain product decisions requiring new explicit contracts rather than extraction names that imply current implementation.

Existing tests inspected or located: ui_diff.rs embedded tests; dictation.rs:523 output trimming/status parsing; voice_input.rs:527 meter/preview; app/tests/voice_input.rs included from tests.rs:91; productivity-core/src/tests.rs. None were run. Acceptance needs draft+image preservation, session switch during voice/report, late/cancelled transcript, subprocess timeout and child cleanup, microphone unavailable, quota/network failure, snapshot+journal analytics, client/server version skew and no clipboard/file side effect until explicit delivery action.

## External sources checked 2026-11-30

- ACP Session Config Options, https://agentclientprotocol.com/protocol/session-config-options, fetched directly. Requires complete configOptions in response and agent update, categories include model/model_config/speed/thought_level, boolean requires advertised capability. It permits changing values while idle or generating. Current ACP only offers select model and effort and rejects busy changes. This is an implementation gap, not permission to expose unsupported provider options.
- Anthropic List Models, https://platform.claude.com/docs/en/api/models/list, fetched directly. Page labels API version 2026-10-21. Documents data/has_more/last_id, input/output limits and capability objects including effort and context management. Current parser reads IDs/max_input_tokens only and requests API version 2023-06-01. Do not infer new schema support until version-specific mock/real acceptance verifies it. Docs alone do not establish subscription OAuth support or a custom gateway schema.
- OpenAI conversation state, https://platform.openai.com/docs/guides/conversation-state, fetched directly. The fetched page included extensive navigation and was truncated by the tool, so no exact retention-duration claim is established here. Provider upstream handles must not replace local durable Session transcript/compaction. Public documented conversation APIs are not proof of support for the observed Codex catalog endpoint.
- Rust std::fs::OpenOptions create_new and std::fs::File::try_lock are suitable authoritative API references for implementation follow-up, but were not fetched in this investigation. Config concurrency conclusions above come from local source, not an external claim.

## Acceptance requirements and honest verification boundaries

Run acceptance in task-owned JCODE_HOME with JCODE_TEST_SESSION=1 and private socket. Do not send synthetic prompts against user history or shared daemon. Fixture providers validate protocol/state without cost. Separately mark real isolated provider workflows and real terminal workflows when exercised.

1. Local and two-client connected clear: seed transcript/tool pairs/compaction/account/model/cwd, queue text/images/draft, clear one viewer, verify old session remains resumable and second viewer retains canonical runtime. Inject register/lease/save/socket failures before and after publication. Verify UI reconciles rejection rather than permanently blanking old session.
2. Resume: missing/corrupt/journal-torn target, live idle/busy target, concurrent cold resumes, duplicate client instances, takeover false/true, source shared by peers, cloud migration epoch, process restart at publication/history/persist boundaries. Ensure one runtime/writer, no deadlock, preserved source on precommit failure, explicit committed switch after delivery failure, correct cwd/MCP/swarm grouping.
3. Alias and argument matrix: bare/args `/clear`, proposed `/new`, named clear, `/reset`, bare/ID/name `/resume`, `/session`, `/sessions`, continue-all aliases and unknown prefix skills. Check sequence parser with quotes/code/URLs and embedded commands. Preserve existing quota reset and cross-session continue semantics.
4. Fork: local, connected busy/idle and SSH; persisted snapshot vs in-memory missing fallback; corrupt parent; terminal launch failure; image prompt/draft provenance; account-bound provider native data; explicit effort/context/worker inheritance matrix. Child must not reuse upstream parent continuation or duplicate in-flight parent work.
5. Rewind: numeric rendered mapping and assistant identity, files-only/conversation/combined, peer busy turn race, provider reset error/cancel, post-commit sidecar cleanup error, journal replay restart, undo before/after restart, retained tool-pair consistency and diagrams. Prevent any discarded upstream branch from resuming.
6. Compaction: actual manual threshold, pair-safe cutoff, empty/refusal/native failure/oversized opaque fallback, budget/model change, reset/rewind during generation, hard-compact supersession, cancellation and daemon restart before polling. Preserve full transcript and correct active tail. Completion success and persistence success must be distinguished.
7. Provider controls: ambiguous same model on multiple routes/accounts, effort changing sibling model/window, unsupported level/tier, failed save after provider mutation, mid-turn next-request speed, request disconnect before ack, manual selection during auth refresh, two model changes while Agent busy, session switch before deferred event. No stale event should authorize sending a draft on the wrong route.
8. Catalog: arbitrary future model absent from fallback arrays in actual backend schema, fresh-cache forced refresh, endpoint/account/credential changes during fetch, optional partial failure, invalid/missing/empty body, pagination missing/repeated cursor, stale in-flight marker and long-lived client publication. Preserve last good state and never send gateway key to official endpoint. Capability metadata unknown remains unknown.
9. Config: concurrent processes change different fields, malformed file, env override, unknown table, symlink/permissions, lock timeout, crash before/after rename, global/private JCODE_HOME scope, cache invalidation in an already-open client. Existing target file remains intact on rejected mutation.
10. Export/copy: last/Nth assistant excluding tool-only rows, code/blockquote blocks, Unicode and wide cells, hidden profile/env/account metadata excluded, redaction, full vs compacted vs rewound history, create-new collision, symlink/path policy, permission/full-disk error, SSH destination/clipboard ownership and no false delivery claim.
11. ACP/CLI/harness: configOptions complete/dependent updates, expired route hash, model/effort rejection, prompt/config race, cancellation, load replay versus resume no-replay, capability negotiation and old daemon safe unsupported without mutation replay. Desktop adapter acceptance remains in its repository.
12. Presentation: width sweep with CJK/emoji/long labels, same limit-bar glyph/colors/used-left convention, live palette and reasoning/alignment controls, save-failure truthfulness, keymap refresh and terminal CSI-u, telemetry opt-out with feedback UI result, support error redaction, onboarding simulation not persisting choices.

Existing relevant test files to preserve/read during implementation: tui/app/tests/clear_runtime_state.rs, swarm_plan_reset_tests.rs, attachment_redirect.rs, slash_command_boundaries.rs, rewind_recovery.rs; remote/ssh_sessions_tests.rs and remote/server_events/model_changed.rs tests/remote_tests fixtures; app-core/server/session_manager_tests.rs, client_target_attach_tests.rs, client_lifecycle_socket_tests.rs, client_lifecycle_cancel_resume_tests.rs, client_checkpoint_tests.rs, client_checkpoint_assistant_tests.rs, client_actions_tests.rs, provider_control_busy_tests.rs, provider_control_tests/{model_catalog,account_invalidation,auth_selection}.rs; base/session_tests/{export_sharing,shared_payload,shared_compaction,compaction_elision,provider_identity_tests}.rs; config/role_transaction_tests.rs; provider-core/catalog_snapshot_tests.rs; provider runtime account_binding_tests.rs and OpenAI catalog/model-state tests; ACP tests.rs and harness runtime_command_compat_tests.rs. They were not run here. Full transitive provider request/streaming recovery, hosted commerce/privacy policy and Desktop behavior remain assigned to other owners.
