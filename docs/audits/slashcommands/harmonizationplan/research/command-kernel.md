# Command kernel evidence

Captured 2026-11-30 at `27477f0df78190e50b3f2d737e7c6fec90495321`. Assigned investigator owns this evidence document only. Parent owns plan tracks 01, 02 and 08 and contract convergence. No product changes, daemon calls, session/settings mutations, commits or pushes were made.

`git diff --stat 005fcbb160 27477f0df7 -- src crates Cargo.toml Cargo.lock` returned no changes. The earlier audit's source revision and this checkout therefore agree for those source paths. This does not assert that documentation or the running installed binary agree. Version-pinned ACP links below retain historical baseline evidence after extraction. Current discovery and parser symbols are [write_available_commands](/Users/siavash/Projects/jcode/src/cli/acp/builtins.rs:157) and [parse_acp_slash_command](/Users/siavash/Projects/jcode/src/cli/acp/builtins.rs:17). Current [prompt execution](/Users/siavash/Projects/jcode/src/cli/acp/prompt_execution.rs:26) and [control wait](/Users/siavash/Projects/jcode/src/cli/acp/control.rs:40) have changed, so the baseline cleanup and cancellation findings below are historical, not current runtime results.

## Findings that determine placement

There is no single execution registry today. The TUI registration lists names, help and a hidden flag. `RegisteredCommand::remote` produces exactly the same fields as `public`, so it does not encode remote eligibility. The execution chains, SSH policy, ACP parsing, wire controls and public API enum remain separate.

Use the existing `jcode-protocol` boundary for neutral command DTOs and pure parsing/catalog selection. A new crate has no demonstrated dependency justification. The bridge must remain independent of application/TUI code. Keep effectful handlers in app-core and client presentation in its adapter. Do not move execution into the DTO module.

Verified dependency edges are root -> jcode-tui -> jcode-app-core -> jcode-base -> jcode-protocol. App-core also directly depends on jcode-harness-api. jcode-sdk -> jcode-harness-api. jcode-harness-api-server -> jcode-harness-api + jcode-transport, with base a dev dependency only. Neither base nor protocol currently depends on harness-api. These are manifest edges, including their documented facade intent, not an inferred runtime call graph. See [root manifest](/Users/siavash/Projects/jcode/Cargo.toml:197), [TUI](/Users/siavash/Projects/jcode/crates/jcode-tui/Cargo.toml:31), [app-core](/Users/siavash/Projects/jcode/crates/jcode-app-core/Cargo.toml:54), [base](/Users/siavash/Projects/jcode/crates/jcode-base/Cargo.toml:113), [protocol](/Users/siavash/Projects/jcode/crates/jcode-protocol/Cargo.toml:7), [bridge](/Users/siavash/Projects/jcode/crates/jcode-harness-api-server/Cargo.toml:8).

Adding base -> harness-api would be technically acyclic with current manifests, but is unnecessary. Prefer harness-api -> protocol only for chosen reused DTOs, or explicit conversion while retaining existing public enum ownership. Parent must choose one at the serial contract gate. Protocol -> harness-api would reverse the desired direction and must not accompany that choice.

## TUI composer, parser and local result chain

1. [App key dispatch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input_key_dispatch.rs:240) calls `input::handle_enter`. [handle_enter](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:2820) handles login, dropped images, picker activation and new-session routing before `send_action`. [send_action](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:1263) submits slash/shell input even while processing. Ordinary text follows queue/interleave policy. This is not a universal command busy policy.
2. [App::submit_input](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:3650) expands paste placeholders for routing and calls `submit_input_with_routing`. That function resets terminal filtering, guards cloud handoff, handles SSH fallback before reading local skills, promotes dropped images and picker activation, takes input, records prompt history, validates size, clears undo/paste state, and commits pending streamed assistant text before pending login/account/SSH target handlers and local command dispatch. Preserve this ordering and image ownership.
3. [dispatch_local_command](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:229) gathers all registered names and calls `find_known_commands`. [find_known_commands](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/slash_command_parser.rs:13), `active_token_before_cursor` and private `scan_slash_tokens` were read in full. The scanner tracks quotes, escapes, inline backticks and line-start fenced code, and recognizes slash tokens at start or after whitespace. It does not parse shell quoting or typed argument schemas. A known embedded token is command syntax. Unknown slash text is not recognized by this scanner.
4. `dispatch_command_sequence` splits on recognized tokens, moves prefix prose into the first command's arguments, and dispatches every segment in order. It ORs claim booleans and does not stop on a handler's displayed error. Example `please /plan inspect /help` is not equivalent to ACP's single leading command. Kernel migration must specify sequence behavior explicitly before replacing this function.
5. `dispatch_single_local_command` first rejects disconnected `/agent` changes, then SSH unsupported policy. SSH fallback allows explicitly audited presentation commands and blocks remaining slash commands. Non-SSH handlers use an ordered short-circuit chain: side, cancel, help, keys, SSH, session, Desktop, dictation, config, latex, colors, log, diff, provider status, debug, model, usage reset, usage, productivity, feedback, telemetry, support, info, auth, developer lifecycle, update rehearsal. Each handler owns its state and rendering. `bool` means claimed, not succeeded.
6. After unclaimed local dispatch, input submission checks `!` shell commands, resolves installed skills, then constructs prompt state. Shell commands are explicitly unavailable for a remote App. Do not replace unknown slash/skill/path handling with a generic command error without preserving the existing path and skill guards.
7. [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs:6) contains `RegisteredCommand` and `REGISTERED_COMMANDS`. `registered_command_entries` at 287 filters hidden entries. `registered_command_names` at 294 includes aliases/hidden entries for recognition. Completion uses `get_suggestions_for` at 507 and scanner `active_token_before_cursor`, then ranking and App-specific model/skill candidates. The registry is reusable metadata after extraction, not proof that every adapter implements every entry.

[handle_cancel_command](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:740) accepts exact `/cancel` and `/stop`. While processing it sets `cancel_requested`, clears interleave/images and pending soft interrupts, and cancels overnight state. A pending retry is cancelled separately. Idle cancellation renders a notice. `/stop` handler acceptance is broader than the explicit registry names observed. Cancel must have an explicit canonical alias contract rather than relying solely on registration.

## Connected local-daemon and SSH chains

[submit_remote_enter_input](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/key_handling.rs:234) and `submit_prepared_remote_enter_input` at 276 share a prepared input contract. Alternate submissions enter [submit_remote_slash_input](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/input_dispatch.rs:339). That function handles `/agents` and `/agent` first, forwards SSH into the shared connected dispatcher, distinguishes dropped paths and unknown slash text from registered commands, handles skill activation, and sends only the trailing skill prompt while retaining prepared images/pastes. For non-SSH registered commands without a skill invocation it restores prepared input and calls local App submission. Thus connected does not mean every slash command executes on the daemon.

The connected dispatcher was read through its cloud/SSH gates and primary controls, with specialist model/workflow branches inspected by bounded ranges. Its ordering is:

- Reject image-losing cloud handoff and pending handoff work, process cloud/local transfer, persist session before outbound handoff.
- `/agents`, remote usage, SSH sessions, then `ssh_runtime_command` if SSH or command is `poke`.
- SSH client reload, audited presentation commands, unsupported local policy. Unknown unregistered SSH slash text goes to ordinary remote prompt processing. Registered but unimplemented SSH commands fail closed later in dispatch.
- Remote git uses daemon input shell with fixed `git status --short --branch`, never laptop CWD interpolation.
- Help, dictation, rewind, reload/client-reload/server-reload, tasks dialog, plugin, MCP, profile, continue/resumeall, rebuild/update, quit, model refresh/picker and further model/workflow controls.

[SSH aliases](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/key_handling_runtime_commands.rs:4) preserve arguments via whitespace splitting. They map premium aliases to explicit mode arguments and defer host aliases to `ssh_host::command`. This code is a legacy adapter to replace under Track10 after the shared catalog contract is frozen.

[RemoteConnection::runtime_command](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/backend.rs:678) allocates a numeric request id, sends `Request::RuntimeCommand { id, command: String, args: Vec<String> }`, then inserts that id into `pending_runtime_commands` only after successful send. [send_request](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/backend_protocol_io.rs:200) serializes newline JSON into the write queue and tracks timing. `next_event` in the same module buffers bytes persistently for cancellation-safe reads and bounds stray/unparseable line tolerance. A queued write is not a successful effect acknowledgment.

[server event rendering](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/server_events.rs:118) settles profile/MCP-specific requests first. A matching generic runtime Error retires the pending id and renders an error before ordinary turn-terminal logic. A RuntimeCommandResult retires its id and renders a system notice, with background cancellation status and poke state handled specially. It does not start or finish a conversation turn. Preserve command request ownership independently from current message identity.

[disconnected fallback](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote.rs:1799) calls the same local dispatch table, then clears input only if claimed. `queue_message_for_reconnect` runs slash commands locally when permitted or retains them with a live-connection notice. Ordinary prepared messages enter the queue and SSH requests immediate reconnect. Do not replay possibly accepted mutating runtime commands automatically on reconnect. Current exactly-once effect execution across disconnect was not established.

[CLI SSH setup](/Users/siavash/Projects/jcode/src/cli/ssh.rs:90) validates flags, creates NativeSsh transport, and launches remote-mode TUI. [transport command](/Users/siavash/Projects/jcode/src/cli/ssh_transport.rs:257) executes the remote `jcode ... server stdio` over system SSH. Handshake validation checks native stdio kind/protocol at 467. `accept_connections` at 538+ bridges socket bytes with `tokio::io::copy`, reconnects with bounded backoff, and owns SSH child shutdown. These paths transport the same internal requests, they are not another slash parser. Full SSH reconnect/resume semantics and SDK SSH adapters remain outside this source trace.

## Wire, server ownership and result ordering

Internal [Request::RuntimeCommand](/Users/siavash/Projects/jcode/crates/jcode-protocol/src/wire.rs:501) has string command and default-empty args. [ServerEvent::RuntimeCommandResult](/Users/siavash/Projects/jcode/crates/jcode-protocol/src/wire/events.rs:182) has id, string command, JSON data and human message. Public [RuntimeCommand](/Users/siavash/Projects/jcode/crates/jcode-harness-api/src/runtime_commands.rs:7) is a closed serde snake_case enum. These are different contracts. Do not close the internal extension path accidentally.

[handle_client runtime branch](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_lifecycle.rs:2545) was read in full through error/result and model-launch handling:

1. `runtime_ssh_loops::control` runs before Agent locking. It supports status and policy stop/off, and poke on. [control](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/runtime_ssh_loops.rs:127) stops continuation at the next turn boundary and explicitly does not cancel the current turn.
2. `background_cancel` runs before Agent locking. [background_cancel](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/runtime_commands.rs:27) validates a plain task id, reads raw ownership status without settling another session's completion, requires matching session, then calls background manager cancel.
3. Supplemental SSH session/loop/account/host handlers precede public enum deserialization. Loop starts/resumes reject active turns. Other supplemental handlers use `try_lock`, returning busy rather than waiting behind the model.
4. Public enum deserialization follows. Profile mutations use active-turn and Agent busy checks. Server reload validates no args, sends a requested result before `handle_reload`, then suppresses duplicate null completion. Requested is not completed.
5. Continue/resumeall call `handle_resume_all_sessions` and translate its result. Refresh-model-list performs actual refresh and bus publication before trying the Agent lock. It can return a busy error after catalog refresh already occurred. Do not label that error as no mutation.
6. Swarm uses `boolean_action`, busy guard and existing feature handler. Subscription reads runtime credentials/API. MCP reuses a live registry if available, otherwise shared client registry while busy, then `runtime_commands::mcp` without holding the Agent lock.
7. Remaining commands use `try_lock` and `runtime_commands::execute`. That function validates arguments, reads/writes actual Agent/provider/config/tool state, and delegates specialist workflows to `runtime_special_commands::execute`. It does not synthesize a successful model answer for unsupported commands.
8. Non-null output sends RuntimeCommandResult. Only daemon loop handlers may supply `next_prompt`; that field is removed before response publication. After dropping Agent guard, the server reuses `start_processing_message` with processing/task/fanout/cancel ownership. Other arbitrary result data cannot launch a prompt. Null output suppresses another result. Failures send `ServerEvent::Error { id, message, retry_after_secs: None, server_resumes: false }`.

[execute](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/runtime_commands.rs:67) has a broad match with role launch, provider evidence, skills/MCP/context/info/cache/memory/swarm/agents/role settings/review policy/transport/fast/telemetry and specialist delegation. `boolean_action` explicitly distinguishes status from toggle. Review/judge/subagent call the real registry swarm tool with session context. [specialist execute](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/runtime_special_commands.rs:82) handles runtime auth, logout, remote gateway, overnight, productivity, retired initiatives and premium settings. Logout confirmation and gateway restart-required output are existing domain contracts. They must not be flattened into a universal boolean success.

Cancellation is its own control path. [pre-Ack cancel dispatch](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_lifecycle.rs:944) queues Ack and signals cancellation before waiting for the shared outbound writer. [cancel_processing_message](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_processing.rs:575) captures turn identity, cancels session resume/descendants, publishes TurnStopped before signalling, requests cooperative cancellation, waits up to 500ms and can abort an unresponsive task. The normal Request::Cancel branch also updates connection processing metadata. Preserve this lock-free priority instead of sending cancel through the general Agent executor. Complete cleanup branches after the cooperative timeout were not fully reviewed here.

## ACP available commands and prompt execution

[write_available_commands](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L940) reads session skills and emits `session/update` with `available_commands_update`. It is called after new/load session responses at 612 and 669. Builtins come from [acp_available_commands](/Users/siavash/Projects/jcode/src/cli/acp/session_configuration.rs:116), exactly model, models, effort with descriptions/input hints. Installed skill names with whitespace or builtin collision are not advertised. Their parser can still resolve skill names through the session registry.

[handle_session_prompt](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L683) validates id/session/content, locates session, atomically claims prompt_running, rejects concurrent prompt with JSONRPC_SERVER_ERROR, then spawns `run_prompt`. [parse_acp_slash_command](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L2011) trims trailing whitespace only, requires leading `/`, splits one name and remaining argument, recognizes model/models/effort, rejects `/models` arguments and passes unknown slash text through. Leading whitespace escapes command interpretation. This differs deliberately from TUI embedded sequences and trim behavior.

[run_prompt](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L1222) handles builtin commands before skills. It calls `run_session_command`, cleans prompt state, emits agent_message_chunk, then returns end_turn with default usage. Parse/execution errors escape to the spawned handler's JSONRPC_INTERNAL_ERROR reporting. Builtin command prompts currently do not pass attached images to their execution handlers. Define attachment acceptance before broadening catalog advertisement.

[run_session_command](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L1423) uses cached UI state for current model/effort. Model mutations call `set_session_model`; `SessionUiState::model_request` maps opaque route id to SetRoute, rejects expired route ids, otherwise SetModel. It waits for matching ModelChanged/error and emits config_option_update before textual result. `/models` requests GetModelCatalog, waits for matching History, applies actual routes/catalog and emits config update. Effort sends SetReasoningEffort, waits for matching ReasoningEffortChanged/error, updates UI state and config update before result. [waiters](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L1596) consume unrelated events and apply model events while waiting, so replacing these with a parallel reader requires a single demultiplexer contract.

Skills resolve from explicit metadata first, otherwise slash or `$skill`; bare invocation sets active_skill for future prompts. Remaining prompt sends Request::Message with active_skill/images at 1302. Event loop maps updates, usage, model changes and matching Done/Error. Cancellation-caused Error completes with stopReason cancelled. [handle_session_cancel](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L752) only forwards Request::Cancel while prompt_running and records cancel_requested. Idle cancel does not send a stray daemon interrupt. `cleanup_prompt_state` clears active id, cancel flag and running flag. Builtin waiters' cancellation behavior and a transport-output failure before cleanup need dedicated acceptance cases, not assumptions.

## CLI, public API and Desktop boundary

[Args Command](/Users/siavash/Projects/jcode/src/cli/args.rs:238) is clap subcommand syntax. [run_main](/Users/siavash/Projects/jcode/src/cli/dispatch.rs:27) has filesystem-only plugin and MCP early routes, SSH routing before local bootstrap, then command-specific handlers. ACP uses its own runtime at 160. Run at 282 calls `run_single_message_command`.

[run_single_message_command](/Users/siavash/Projects/jcode/src/cli/commands.rs:2662) constructs provider, registry and an in-process Agent, restores session if requested, then `run_single_message_with_agent` selects JSON/capture, NDJSON/streaming or plain execution. Plain calls Agent::run_once at 2973, capture calls run_once_capture at 3091, streaming calls run_once_streaming_mpsc at 3233. It does not route through the TUI or ACP slash parser. This is a verified exception to treating every `jcode run` invocation as shared-daemon execution. Do not promise CLI slash parity without an explicit new adapter and compatibility decision. Existing explicit `jcode model`, `server`, `memory`, provider/auth commands remain separately authorized CLI contracts.

[ApiRequest::RuntimeCommand](/Users/siavash/Projects/jcode/crates/jcode-harness-api/src/requests.rs:199) carries session id, public enum and args. API docs say invalid/unavailable actions error. Public output includes session id, enum, JSON data and message, with additive data fields clients must ignore when unknown. [SDK runtime_command](/Users/siavash/Projects/jcode/crates/jcode-sdk/src/client.rs:1065) sends the typed request even if hello lacked capability because a point-in-time probe may fail while busy. It expects ApiEvent::RuntimeCommandResult and returns RuntimeCommandOutput or error.

[bridge hello](/Users/siavash/Projects/jcode/crates/jcode-harness-api-server/src/lib.rs:371) probes daemon capabilities. It advertises runtime_commands only if confirmed, preserves API v1 negotiation, then pumps both directions with single-threaded translation state. Before unsupported runtime command dispatch, [reprobe](/Users/siavash/Projects/jcode/crates/jcode-harness-api-server/src/lib.rs:487) uses a disposable connection. Probe failure returns Internal with command-not-executed wording, explicit unsupported returns UnknownRequest safe-upgrade guidance. It does not reattach the live session or replay mutation.

[request translation](/Users/siavash/Projects/jcode/crates/jcode-harness-api-server/src/translate.rs:416) checks support, validates typed ApiRequest and nonempty attached session, allocates legacy id, records `(legacy_id, api_id, RuntimeCommand)` and emits legacy string request. Attached-session mismatch is rejected before this block. [result translation](/Users/siavash/Projects/jcode/crates/jcode-harness-api-server/src/translate.rs:1628) consumes matching pending ownership, validates public enum, replies once with session id/data/message. Unmatched result is ignored. Scoped error handling at 1546 correlates pending controls without ending another turn. Legacy unscoped error handling at 2553 also mutates observed activity before matching pending_simple. This is a migration-sensitive difference that needs a regression test for older daemon mode.

Desktop source is in a separate repository and was not inspected. The checked boundary is the versioned harness API, bridge and SDK. Client names beginning `jcode-desktop-` select crash-on-disconnect behavior in bridge state construction. No claim is made about Desktop composer, palette, native dialogs or its adapter implementation. Parent must require paired Desktop acceptance and actual consumer header/contract updates from that repository owner.

## Proposed module and contract seam

This is a proposed contract for parent convergence, not an implemented API. Reuse wire framing, public result DTO, route selection, SkillRegistry resolution, existing cancellation and domain handlers.

```text
crates/jcode-protocol/src/command/
  mod.rs          exports only
  descriptor.rs   canonical ids, aliases, descriptions, argument hints
  invocation.rs   origin, lexical span, raw and parsed arguments
  capability.rs   client/host/session availability and reason
  result.rs       outcome, error, request correlation and completion semantics
  event.rs        catalog revision/update DTOs
  parse.rs        pure scanner, explicit grammar profile
  catalog.rs      static metadata and collision validation
  resolve.rs      descriptor + capability snapshot -> route decision
```

Keep each cohesive file <=500 physical lines, including tests and header. If catalog metadata exceeds 500, split by domain modules owned by the same catalog exporter. Use compile-time ids and a deterministic duplicate/alias collision check across them. Do not create a giant descriptor with embedded App callbacks.

Proposed contracts to freeze before Track10 writes adapters:

| Contract | Required fields and behavior |
| --- | --- |
| CommandId | Stable wire id, independent display alias. Retain unknown internal extension string in adapter until negotiated catalog supports it. |
| CommandDescriptor | Canonical id, aliases, summary, input hint/schema version, owner, effect class, execution class, allowed grammar profiles, attachment policy. Alias model/models behavior can differ by adapter today and must be explicitly resolved. |
| Invocation | Request id, target session, source client id, origin Tui/ACP/CLI/API, canonical id, raw text/argument tail, typed action, observed catalog revision. Byte spans must remain UTF-8-safe. No credentials in catalog/debug output. |
| Availability | Available, unsupported, disconnected, busy, needs authentication, needs confirmation, or stale catalog. Include reason and owner host. A UI snapshot is advisory, server revalidates at execution. |
| StateOwner | ClientPresentation, RuntimeSession, RuntimeHost, ClientFilesystem, RuntimeFilesystem, or coordinated handoff. Data ownership does not move because a view displays it. |
| EffectClass | Read, mutate session, mutate host, launch workflow, coordinated reload. Read refresh may have effects. Describe partial effect before error, such as catalog-refreshed-but-busy. |
| ExecutionClass | Immediate control without Agent lock, Agent-exclusive, or turn workflow. Stop/status and cancel have separate scheduling. |
| CommandOutcome | Success with structured data and message, requested with later completion, confirmation-required, rejected with stable code, failed with partial-effects declaration. Runtime command completion must never implicitly finish a model turn. |
| CatalogUpdate | Session/host identity, monotonically scoped revision or content digest, descriptors and availability. Snapshot replacement semantics and stale handling must be explicit. |
| Client adapter | Parse grammar profile, resolve ownership, preserve prepared attachments, send existing control/message, correlate reply, render native UI or notice. Adapter cannot execute remote filesystem operations locally. |

Do not immediately change the existing internal RuntimeCommand request/event schema. First add descriptor/catalog capability negotiation and convert to existing typed controls, preserving old clients and string extensions. A future wire version requires old/new client-daemon fixtures. API v1 additive fields alone cannot safely add unknown variants to a closed enum without fallback or capability gating.

Track01 owns new protocol contracts/pure catalog implementation and its tests. Track10 owns all existing adapters below. Bootstrap is serial: parent freezes ids/grammar/availability and publishes DTO signatures, Track01 adds exports, Track10 converts one adapter per passing gate. No concurrent writes to protocol wire.rs, harness-api enum, TUI registry, ACP or bridge. Parent allocates each modified file to one owner at a time. A disabled adapter can read a shared catalog only after its equivalent dispatch conversion is present and tested. Avoid advertising implementation that is still planned.

## File sizes and cohesive extraction handoff

These are physical counts measured with `wc -l` at baseline, including inline tests. This is the inspected command corridor, not the complete transitive Agent/tool/provider closure. The complete lexical tracked-code inventory is [code-file-inventory.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/code-file-inventory.json:1), with every candidate retained and flags defined below.

| File relative to repository | Lines | Extraction candidate and consuming owner |
| --- | ---: | --- |
| src/cli/acp.rs | 2139 | command parser/executor, output writer, model waiters separate cohesive modules, ACP adapter Track10 |
| src/cli/args.rs | 1243 | existing nested args modules retain clap ownership, CLI adapter Track10 |
| src/cli/dispatch.rs | 1622 | subcommand routing and server bootstrap separate, CLI adapter Track10 |
| src/cli/commands.rs | 3482 | in-process run execution/output/continuation separate from cloud and management handlers, CLI adapter Track10 |
| src/cli/ssh_transport.rs | 1295 | options/handshake/socket proxy/process lifecycle separate, transport owner, no parser migration needed |
| crates/jcode-tui/src/tui/app.rs | 2799 | root state/module declarations only relevant wiring, avoid broad state rewrite, TUI Track10 |
| crates/jcode-tui/src/tui/backend.rs | 1538 | runtime controls and pending request correlation into backend runtime module consumed by RemoteConnection, TUI Track10 |
| crates/jcode-tui/src/tui/app/input.rs | 4132 | prepared composer submission and skill routing separate from clipboard/key editing, TUI Track10 |
| crates/jcode-tui/src/tui/app/commands.rs | 3614 | domain handler families preserve App entry methods, TUI Track10 |
| crates/jcode-tui/src/tui/app/commands_dispatch.rs | 626 | move SSH ownership policy into shared descriptors after adapter conversion, move tests to dedicated module, TUI Track10 |
| crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs | 1792 | registry metadata and completion catalog projection separate from App undo/onboarding/model ranking, Track01 catalog with Track10 adapter |
| crates/jcode-tui/src/tui/app/remote.rs | 2057 | disconnected input/queue and tick recovery remain distinct, TUI Track10 |
| crates/jcode-tui/src/tui/app/remote/input_dispatch.rs | 1125 | prepared slash routing, voice/transcript, tests separate, TUI Track10 |
| crates/jcode-tui/src/tui/app/remote/key_handling.rs | 2065 | command domain adapter modules separate from key-event module already extracted, TUI Track10 |
| crates/jcode-tui/src/tui/app/remote/server_events.rs | 3499 | request-scoped command settlement module before ordinary turn rendering, TUI Track10 |
| crates/jcode-app-core/src/server/client_lifecycle.rs | 3865 | runtime command request handler with explicit borrowed server context, server adapter Track10 |
| crates/jcode-app-core/src/server/runtime_commands.rs | 1152 | profile, MCP, settings/report handlers, tests separate, server adapter Track10 |
| crates/jcode-app-core/src/server/runtime_ssh_accounts.rs | 681 | account action parsing/settings/confirmation and execution separate, server adapter Track10 |
| crates/jcode-app-core/src/server/runtime_ssh_host.rs | 652 | bounded/redacted file read, config write and maintenance separate, server adapter Track10 |
| crates/jcode-app-core/src/server/client_processing.rs | 987 | cancellation lifecycle separate from start/complete and interrupt queue, server control owner |
| crates/jcode-app-core/src/server/client_actions.rs | 1195 | continuation handler reused by runtime continue, domain owner, no blanket rewrite |
| crates/jcode-protocol/src/wire.rs | 1087 | request families may split declarations with reexports, wire owner serial with Track01 |
| crates/jcode-protocol/src/wire/events.rs | 1207 | event families may split with reexports, wire owner serial with Track01 |
| crates/jcode-harness-api/src/events.rs | 689 | runtime-control DTO family extracted with stable public reexports, API Track10 |
| crates/jcode-harness-api-server/src/lib.rs | 967 | capability probes and stream pump separate, bridge Track10 |
| crates/jcode-harness-api-server/src/translate.rs | 3474 | runtime command translation/correlation module, bridge Track10 |
| crates/jcode-sdk/src/client.rs | 1752 | runtime API methods into module preserving Client impl, SDK Track10 |
| crates/jcode-sdk/src/ssh.rs | 984 | transport lifecycle, inspected only as boundary/count, SDK transport owner |
| crates/jcode-sdk/src/native_ssh.rs | 648 | handshake and process transport, inspected only as boundary/count, SDK transport owner |

Nearby files already <=500 include slash_command_parser 159, input_key_dispatch 264, backend_protocol_io 264, ACP configuration 221, ACP prompt content 104, CLI ssh 420, runtime_special_commands 493, runtime_ssh_loops exactly 500, runtime_ssh_sessions 175, harness requests 408, runtime command DTO 49 and bridge control_replies 71. Do not extract merely to produce more files. Every proposed chunk must retain a single state owner and list actual callers.

Header requirement applies to every proposed new/modified code file and reused file. The first comment must state purpose and outbound module tree. Reused files also list inbound consuming files. Example for protocol parse.rs:

```rust
//! Purpose: recognize command tokens under an explicit client grammar.
//! Outbound module tree: command::{descriptor, invocation}.
//! Inbound consuming file tree: tui/app/{commands_dispatch,state_ui_input_helpers}.rs;
//! src/cli/acp/commands.rs; protocol/command/parse_tests.rs.
```

For adapter headers, use actual concrete dependencies: TUI runtime control -> backend send_request + protocol request + App presentation, bridge runtime adapter -> API request/event + pending correlation + legacy JSON, server runtime handler -> existing domain handlers + Agent/session controls. Do not claim all consumers until import/caller search has been checked after extraction. Update reused facades and public exports' inbound trees too. Parent phase00 owns repository-wide convention, this document does not authorize changes outside the command corridor.

## Phase00 inventory and existing checks

The JSON inventory reads `git ls-files`, explicit code extensions and file bytes only. It contains 3040 code candidates and 829 files above 500 physical lines, grouped by crate/top-level directory. Extension counts are rs 2658, py 195, sh 97, sql 47, ts 25, ps1 7, js 6, html 3, css 1 and swift 1. All vendor/test/generated candidates are retained, not silently excluded. `test_path` uses `tests`/`fixtures`, path components ending `_tests`/`_test`, filename prefixes `test_`/`tests_` and filename suffixes `_tests`/`_test`/`.test`. A `test` directory alone does not classify a helper. `vendor_path` uses vendor/vendored/third-party/node_modules components. `generated_path_or_header` uses generated/gen components or `auto-generated`/`automatically generated` text in the first50 lines. The [collector](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/collect-code-inventory.py) reproduces all retained rows. The generated marker flags the diagnostics string in `support.rs`, a known lexical false positive that requires semantic classification. These are exact lexical rules recorded in the inventory method and generation source, not semantic certification. Inline tests stay with their production file. Unknown languages/non-code extensions and embedded generated strings require separate classification before a first-party-only enforcement claim.

Existing [check_code_size_budget.py](/Users/siavash/Projects/jcode/scripts/check_code_size_budget.py:1) scans production Rust under src/crates, uses a 1200-line ratchet baseline and prevents growth/new oversized files. [check_test_size_budget.py](/Users/siavash/Projects/jcode/scripts/check_test_size_budget.py:1) has a separate Rust test baseline and test path predicate. Neither implements the user's 500-line standard or non-Rust scope. [check_dependency_boundaries.py](/Users/siavash/Projects/jcode/scripts/check_dependency_boundaries.py:1) runs cargo metadata --no-deps, checks direct internal dependencies of *-types crates, allows other type crates/message types and warns on some unlisted non-type dependencies. It is not a complete module graph/cycle/header checker.

[CI](/Users/siavash/Projects/jcode/.github/workflows/ci.yml:69) checks lock freshness, warning budget, production/test size ratchets, panic/swallowed-error budgets, dependency boundaries, SDK parity and wildcard reexports. [check_guardrails.sh](/Users/siavash/Projects/jcode/scripts/check_guardrails.sh:89) also invokes boundary checks. [check_module_files.py](/Users/siavash/Projects/jcode/scripts/check_module_files.py:1) checks missing declared Rust modules. [analyze_root_crate.py](/Users/siavash/Projects/jcode/scripts/analyze_root_crate.py:1) does static top-level root reference analysis and SCC computation, including import aliases. It does not prove dynamic call reachability or all-crate module ownership. Existing headers range from descriptive `//!` purpose text to bare `use super::*`, as recorded per file in inventory's first_nonblank field. There is no verified universal inbound/outbound header convention yet.

Tool availability checked with command -v: cargo-deny and jq are installed. cargo-modules and cargo-udeps were not found. Cargo metadata and existing Python checks are sufficient for manifest graph evidence without installing tools.

Proposed phase00 checks, owned by root, should extend existing infrastructure: tracked-file inventory with explicit classification overrides and 500-line change gate, structured first-comment purpose/outbound/inbound schema with stale-path detection, manifest graph SCC plus forbidden layering edges, module declarations/import graph compared with declared trees, and an exception ledger with owner/reason/boundary/expiry. Regex import analysis must remain labelled approximate for macros/include!/cfg/dynamic registration. Do not use a global 500-line failure to force an unrelated repository rewrite in a command migration.

## Checked tests, acceptance and gaps

Source-read tests, not executed in this documentation task:

- [registry tests](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/command_registry_tests.rs:1) check duplicate names and selected aliases. They do not prove handlers exist for every registration.
- Parser inline tests check embedded known tokens, URLs/paths/code and active partial completion. [SSH capability matrix](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/input_dispatch.rs:846) iterates registry entries and exercises structured SSH submissions/fail-closed skills. Read source, no runtime claim.
- [runtime command rendering tests](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/server_events/runtime_command_tests.rs:84) check that runtime Error preserves an active turn and clears request ownership. Result test at 169 checks rendering without disrupting turn.
- [ACP command tests](/Users/siavash/Projects/jcode/src/cli/acp/tests.rs:313) check exact advertised builtins, parser variants, invalid `/models` args, unknown text and leading-space escape.
- [real bridge fixture tests](/Users/siavash/Projects/jcode/crates/jcode-harness-api-server/src/runtime_command_compat_tests.rs:28) use duplex API stream plus a fixture Unix daemon socket and check timed-out hello recovery, stale capabilities, older daemon safe failure and probe failure. They assert mutating request forwarded at most once and no session reattachment. These are representative transport fixtures, not an installed production daemon or Desktop acceptance run.
- [runtime executor tests](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/runtime_commands.rs:925) check background task session ownership and real-state reporting with test Agent/provider. They do not establish all command argument/capability combinations.

Production acceptance gates for implementation must use a dedicated JCODE_HOME, JCODE_TEST_SESSION=1 and private socket, preserving user history. Require old/new bridge-daemon-client compatibility, catalog changes without restart, exact target-session/host effect ownership, unknown aliases/paths/quoted/code text, Unicode byte spans, leading-space ACP escape, multiple TUI commands with partial failure, attachments/pastes, active-turn busy status/stop/cancel, partial refresh error, scoped and legacy error correlation, reconnect before/after write without automatic mutation replay, role workflow launch, skill collision/dynamic updates and Desktop native adapter behavior. Verify actual state before/after, not only returned model text or metadata equality. Acceptance must show unsupported means no effect and requested reload is not completion. Match checks to each descriptor and handler class.

Uncovered paths remain explicit: complete Desktop/mobile/web composers, TypeScript request generation, every CLI management subcommand, every TUI handler's domain effects, full SDK SSH lifecycle, complete provider/tool transitive closure, ACP builtin waiter cancellation races, post-timeout server cancel cleanup, live installed daemon behavior and every existing test execution. No exhaustive execution or call-graph claim is made. Repository-wide inventory is lexical only. Parent must allocate these gaps to the relevant owners before claiming end-to-end harmonization.

## Current public protocol references

Fetched 2026-11-30 from authoritative ACP documentation, current pages labelled v1. No external command design was treated as a mandate to rewrite existing Jcode behavior.

- https://agentclientprotocol.com/protocol/slash-commands states agents MAY advertise available_commands_update after session creation, may replace the list dynamically, descriptors contain name/description/optional input hint, and invocation is ordinary session/prompt text with possible other content blocks. It does not require all internal Jcode controls to be advertised or define Jcode's embedded sequence grammar.
- https://agentclientprotocol.com/protocol/prompt-turn states initialization/session setup precede prompts and updates can occur outside active prompt turns. Cancellation completes the pending prompt lifecycle. Capability-gated notices have no delivery acknowledgment and cannot carry correctness-critical completion. Therefore catalog changes and command completion must not depend on a toast being visible.
- https://agentclientprotocol.com/protocol/initialization defines integer major-version negotiation and optional capabilities, with omitted capabilities unsupported. Jcode bridge's transient-probe retry is its own internal compatibility behavior, not permission to infer ACP peer capabilities. Additive catalog support should use explicit negotiation and preserve absent-capability fallback.

The fetched current pages can evolve. Pin protocol fixtures/schema revision during implementation and recheck exact cancellation/extension schema before adopting new variants. Public docs do not prove the checked Jcode implementation conforms in every branch.
