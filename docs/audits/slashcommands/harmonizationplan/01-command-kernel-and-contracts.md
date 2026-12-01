# 01. Command kernel and contracts

Status: proposed production implementation plan. Source baseline is `27477f0df7`. ACP gap evidence below is historical source inspection at that baseline. Current command discovery and parsing remain in [write_available_commands](/Users/siavash/Projects/jcode/src/cli/acp/builtins.rs:157) and [parse_acp_slash_command](/Users/siavash/Projects/jcode/src/cli/acp/builtins.rs:17). Current prompt cleanup and control waiting have changed in [run_prompt_inner](/Users/siavash/Projects/jcode/src/cli/acp/prompt_execution.rs:26) and [control wait](/Users/siavash/Projects/jcode/src/cli/acp/control.rs:40), so baseline gap claims require fresh qualification. This document does not report a runtime qualification pass. Tracks 01 through 08 are parallel build tracks with explicit dependencies below. Tracks 09 through 12 perform serial contract convergence, client migration, qualification, and release.

## Goal and scope

Give every client one reusable command contract for recognition, availability, arguments, target authority, execution, cancellation, and results. Preserve Jcode's useful existing behavior and explain semantic collisions. A registered spelling, a completion entry, and an executable command are distinct facts until this work makes them derive from the same descriptor and capability rules.

Track 01 owns the command kernel and shared contract types. Per the root [command ownership register](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/command-ownership.json:5), it also owns `/help`, `/?`, `/commands`, topic-help availability and `/exit` alias/detach semantics. Implement reusable help projections from descriptors and lifecycle intent/receipt contracts here. Track 08 supplies rendering and restart state preservation, track 05 supplies background ownership, and track 10 owns concrete legacy adapter edits. All other domain services remain in their assigned tracks. Every family in the 149-file audit must acquire a descriptor or an explicit migration-only disposition. There is no fallback that pretends a provider-specific commercial service exists.

Covered families are exhaustive at the kernel boundary:

- Session lifecycle, naming, navigation, branching, transcript selection/export, checkpoint/rewind, compaction, and context inspection, implemented by track 02.
- Policy, permissions, sandbox, workspace trust, access, and privacy enforcement, implemented by track 03.
- Skills, plugin commands, MCP prompts, instructions, reload, and configuration import, implemented by track 04.
- Durable tasks, workers, agents, scheduling, loops, supervision, background continuation, cancellation, and review coordination, implemented by track 05.
- Workflow recipes, code review, verification, research, commit/PR/release workflow preparation and durable scheduling, implemented by track 05.
- Artifact/design/render/export/publishing services, implemented by track 06.
- Remote, SSH, cloud, project/session transfer, external integrations, provider cloud setup, commercial/entitlement/recovery service choices, privacy account links, promotional lessons/media, mobile and Desktop handoff, implemented by track 07.
- Provider/model/account/settings controls, usage analytics, native presentation, diagnostics/support, restart/update lifecycle and voice/wellbeing interfaces, implemented by track 08. Help and exit remain track 01. Shared views consume track 07 commercial/privacy/recovery contracts.

Track 09 must reconcile this family map against all 149 individual reports, the Jcode registered spellings, callable aliases, artifact-only names, removed names, hidden names, and dynamic entries. A count match alone cannot pass coverage.

## Evidence and entry conditions

Read the [resolution map](/Users/siavash/Projects/jcode/docs/audits/slashcommands/06-resolution-and-client-behavior.md), [Jcode inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/02-jcode-inventory.md), [coverage matrix](/Users/siavash/Projects/jcode/docs/audits/slashcommands/07-coverage-matrix.md), [reuse map](/Users/siavash/Projects/jcode/docs/audits/slashcommands/09-jcode-capabilities-to-reuse.md), and each linked individual report before assigning command semantics. Those maps cite the earlier audit baseline `005fcbb160`. Their links are planning inputs until reconciled against `27477f0df7` by routed child evidence.

K-R1 source evidence is supplied by [child kernel report](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/command-kernel.md:1). Its full chains and bounded gaps are retained, with the controlling paths below. Source inspection proves control flow only. Live runtime and external Desktop acceptance remain blocking qualification gates.

| Verified current source chain | Consequence for the proposed kernel |
| --- | --- |
| [key dispatch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input_key_dispatch.rs:240) → [handle_enter](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:2820) → [submit_input](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:3650) → [local dispatch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:229) → [scanner](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/slash_command_parser.rs:13) → ordered domain handlers and native notices | Preserve prepared image/paste ownership, pre-dispatch login/session handling, embedded sequences and claimed-versus-succeeded distinction. Sequences currently continue after displayed errors. Freeze stop/continue semantics explicitly |
| [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs:6) → public filtering at 287, recognition names at 294, completion at 507; unclaimed local dispatch then shell/skill/prompt path in [input](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:3774) | Hidden recognition and public advertisement differ. Preserve longest skill names, paths, completion insertion and trust boundaries |
| [remote enter](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/key_handling.rs:234) / [alternate slash input](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/input_dispatch.rs:339) → agent/SSH/skill priorities → local App submission for some non-SSH commands | Connected does not imply daemon execution. Descriptor route classes must preserve actual ownership |
| [SSH runtime alias mapping](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/key_handling_runtime_commands.rs:4) → [runtime send](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/backend.rs:678) → [JSON queue](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/backend_protocol_io.rs:200) → server chain below → [request-scoped result/error rendering](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/server_events.rs:118) | Pending IDs begin only after successful send. Queued is not executed. Control results never implicitly end a model turn |
| [disconnected fallback](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote.rs:1799) → same local dispatch or retained reconnect input; [SSH CLI setup](/Users/siavash/Projects/jcode/src/cli/ssh.rs:90) → [server stdio transport](/Users/siavash/Projects/jcode/src/cli/ssh_transport.rs:257) | No automatic replay of possibly accepted mutations. Full SSH reconnect cleanup remains track 07/10/11 acceptance |
| [string runtime wire](/Users/siavash/Projects/jcode/crates/jcode-protocol/src/wire.rs:501) → [server branch](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_lifecycle.rs:2545) → prelock loop control/background cancel → supplemental SSH session/loop/account/host handlers → public enum parse → [executor](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/runtime_commands.rs:67) / [specialists](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/runtime_special_commands.rs:82) → [result event](/Users/siavash/Projects/jcode/crates/jcode-protocol/src/wire/events.rs:182) | Preserve internal string extensions and lock-free controls. Refresh can mutate catalog then return busy. Server reload requested is not complete. Only daemon loop handlers can supply stripped next_prompt launch intent |
| [pre-Ack cancel](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_lifecycle.rs:944) → [cancel_processing_message](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_processing.rs:575) | Preserve priority before Agent locking, turn identity, descendant stop, TurnStopped publication, cooperative timeout/abort. Complete post-timeout cleanup remains a track 10/11 blocking trace and race acceptance |
| [ACP available commands](/Users/siavash/Projects/jcode/src/cli/acp/builtins.rs:157) / [builtin list](/Users/siavash/Projects/jcode/src/cli/acp/session_configuration.rs:116) → [session prompt](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L683) → [parser](/Users/siavash/Projects/jcode/src/cli/acp/builtins.rs:17) → [run_prompt](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L1222) → [session command](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L1423) → [matching-event waiters](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L1596) → config update/text/end_turn or JSON-RPC error | Exactly model/models/effort at baseline, still recognized by the current parser. Leading-space escape and unknown prompt fallback differ from TUI. Builtin attachment policy and waiter cancellation/cleanup need explicit tests. One event demultiplexer owns unrelated events |
| [CLI dispatch](/Users/siavash/Projects/jcode/src/cli/dispatch.rs:27) → [in-process run](/Users/siavash/Projects/jcode/src/cli/commands.rs:2662) → plain/capture/streaming Agent calls at 2973/3091/3233 | Existing run text is not a slash adapter. A new deterministic CLI command route needs explicit syntax and compatibility, no silent interception of ordinary prompt text |
| [public request](/Users/siavash/Projects/jcode/crates/jcode-harness-api/src/requests.rs:199) / [SDK](/Users/siavash/Projects/jcode/crates/jcode-sdk/src/client.rs:1065) → [bridge hello](/Users/siavash/Projects/jcode/crates/jcode-harness-api-server/src/lib.rs:371) / [reprobe](/Users/siavash/Projects/jcode/crates/jcode-harness-api-server/src/lib.rs:487) → [translation](/Users/siavash/Projects/jcode/crates/jcode-harness-api-server/src/translate.rs:416) → legacy server → [result translation](/Users/siavash/Projects/jcode/crates/jcode-harness-api-server/src/translate.rs:1628) | SDK may send after absent hello capability, bridge probes safely. Preserve attached-session validation and request correlation. Closed public enum cannot gain arbitrary variants safely through additive fields alone |

Final bounded source closure is retained in [source-closure report](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/source-closure.md:1):

- ACP [builtin branch](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L1230) cleans prompt state before result/output errors. However [control cancellation](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L752) does not cancel or time out model/catalog/effort waiters. [reader](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L441) holds its mutex over `read_line`, and [output](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L1586) failures in ordinary prompt paths can return before cleanup. [close](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/src/cli/acp.rs#L783) removes the session map entry but does not join the Arc-held task. Track 10 must implement one demultiplexer, bounded cancellation-aware waiters, prompt-state guard and close/join ownership. Test fresh prompt after every failure and applied-before-cancel receipts.
- Full [server cancellation](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_processing.rs:575) waits 500ms cooperatively then 2000ms for abort release, retires task/processing/message ownership and emits scoped terminals with epoch-conditional reset. [foreign/idle path](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_processing.rs:744) avoids arming idle cancellation and uses delayed epoch reset for another connection's turn. Track 05/10 must prevent a new turn overlapping resources still held after abort timeout, with real blocked-task acceptance.
- Rust SDK [system SSH options/command](/Users/siavash/Projects/jcode/crates/jcode-sdk/src/ssh.rs:82) run API bridge, [connect](/Users/siavash/Projects/jcode/crates/jcode-sdk/src/client.rs:407) guards hello with watchdog, [owned process spawn](/Users/siavash/Projects/jcode/crates/jcode-sdk/src/ssh.rs:636) / [shutdown](/Users/siavash/Projects/jcode/crates/jcode-sdk/src/ssh.rs:564) kill/reap only owned process groups. [shared master](/Users/siavash/Projects/jcode/crates/jcode-sdk/src/ssh.rs:380) has private control storage and owner lifetime. [request timeout](/Users/siavash/Projects/jcode/crates/jcode-sdk/src/client.rs:593) removes waiters but cannot prove no effect. [reader](/Users/siavash/Projects/jcode/crates/jcode-sdk/src/client/reader.rs:4) can fan out late replies. Track 07/10 must preserve target ownership and explicit reconnection without mutation replay.
- Native SDK [pin verification](/Users/siavash/Projects/jcode/crates/jcode-sdk/src/native_ssh.rs:147) rejects certificates and has no TOFU/fallback; [worker](/Users/siavash/Projects/jcode/crates/jcode-sdk/src/native_ssh.rs:181) sends close without retained join handle; [client connect](/Users/siavash/Projects/jcode/crates/jcode-sdk/src/native_ssh.rs:405) currently applies sequential SSH and hello budgets despite a total-budget comment. Track 07/10 must define bounded closure/deadlines and custom-transport event/reconnect behavior. It cannot claim generic cloneable global events.
- TypeScript is handwritten. [protocol](/Users/siavash/Projects/jcode/sdk/typescript/src/protocol.ts:44) → [runtime client](/Users/siavash/Projects/jcode/sdk/typescript/src/client.ts:811) → [public exports](/Users/siavash/Projects/jcode/sdk/typescript/src/index.ts:14), with [tsc/package checks](/Users/siavash/Projects/jcode/sdk/typescript/package.json:1) and [source-reading schema parity](/Users/siavash/Projects/jcode/sdk/typescript/test/schema-parity.test.ts:61), requires serial track 10 updates when the Rust enum moves. [runtime fixtures](/Users/siavash/Projects/jcode/sdk/typescript/test/runtime-commands.test.ts:1) prove intended one-request/no-prompt behavior only when executed. No Rust-to-TS generator currently exists.

Desktop remains external and uninspected. The bridge/SDK boundary above is verified. Native Desktop composer/dialog behavior must be supplied by its repository owner before release. Mobile/web composers belong to track 07 counterpart work. Inspected source gaps above are concrete implementation work, while runtime acceptance remains unrun.

Child-verified dependency decision K-R2: `jcode-base` already depends on `jcode-protocol` and has no `jcode-harness-api` dependency. Protocol does not depend on harness-api. App-core depends on both base and harness-api. Place shared DTOs and pure syntax/catalog modules in existing `jcode-protocol`, with harness-api conversion/re-exports and base consumers through its existing dependency. No demonstrated need exists for a new crate. Retained absolute manifest links and the final checked graph remain required before K2.

K-R3 has an inspected-corridor extraction ledger below and a complete lexical [tracked code inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/code-file-inventory.json:1). The inventory contains 3040 code candidates and 829 above 500 physical lines. Lexical vendor/generated/test flags are not semantic exclusions. Domain owners must close the transitive closure for their actual consumers and add per-file decisions before implementation completion. Phase 00 owns repository-wide classification and checks.

Entry conditions are an immutable baseline, retained audit evidence, root-approved ownership register, a 149-report coverage ledger, and investigator path/dependency findings. Implementation may start on isolated schema and parser work only after the relevant research gate closes. Runtime integration waits for the named handoffs.

## Existing behavior versus proposed behavior

Child jaguar reports that `git diff 005fcbb160..27477f0df7 -- src crates Cargo.toml Cargo.lock` is empty, reconciling product-source baseline content. Retained path evidence still supplies exact links at the required baseline. CLI `run` is a separate in-process Agent path and does not invoke TUI/ACP slash dispatch. A CLI prompt containing `/model` cannot stand in for a slash-route acceptance test.

The audit reports whole-input built-in scanning in local TUI, built-ins before skill resolution, longest installed-skill name matching, separate connected dispatch, SSH guards, and a separate ACP parser. These are audited observations at the earlier baseline, not permission to flatten all clients into one behavior silently. The investigator must confirm the exact paths at the required baseline.

The new descriptor catalog, invocation lifecycle, uniform availability projection, and modules below are proposals. They do not exist merely because this document names them. Recognition compatibility is a product decision recorded per client. Changing embedded command execution or unknown-name fallback requires a migration decision, examples, and tests.

The official [command reference](https://code.claude.com/docs/en/commands#all-commands) describes command execution at message start. [Mid-prompt completion](https://code.claude.com/docs/en/interactive-mode#complete-a-command-mid-prompt) inserts text. Jcode's audit describes different execution rules. Preserve that distinction in migration documentation and acceptance fixtures.

## Proposed module tree, owners, and reusable interfaces

Use the verified existing neutral protocol boundary. Manifest evidence: [root](/Users/siavash/Projects/jcode/Cargo.toml:197), [TUI](/Users/siavash/Projects/jcode/crates/jcode-tui/Cargo.toml:31), [app-core](/Users/siavash/Projects/jcode/crates/jcode-app-core/Cargo.toml:54), [base](/Users/siavash/Projects/jcode/crates/jcode-base/Cargo.toml:113), [protocol](/Users/siavash/Projects/jcode/crates/jcode-protocol/Cargo.toml:7), [bridge](/Users/siavash/Projects/jcode/crates/jcode-harness-api-server/Cargo.toml:8). Root → TUI → app-core → base → protocol is the existing direction. SDK → harness-api and bridge → harness-api/transport remain independent of application execution.

```text
crates/jcode-protocol/src/command/            track 01, proposed neutral DTOs and pure kernel
  mod.rs                                    exports and schema version
  descriptor.rs                             CommandId, aliases, grammar, effect classification
  invocation.rs                             InvocationId, target authority, expected revision, scope
  capability.rs                             availability and reason projection
  result.rs                                 typed outcomes and stable error codes
  event.rs                                  cursor, progress, terminal outcome, cancellation state
  parse.rs                                  source spans and token-aware parsing
  catalog.rs                                immutable descriptor assembly and validation
  resolve.rs                                built-in/skill/plugin/MCP precedence
  compatibility.rs                          explicit collision and migration policy
  tests/                                    table-driven grammar and compatibility fixtures
```

`jcode-harness-api` converts or re-exports compatible DTOs. `jcode-base` consumes protocol through its existing dependency. Protocol's kernel is pure syntax/catalog/DTO code, with no execution, credential, provider, TUI or app-core imports. Domain modules depend on contracts. Track 09 freezes the final checked graph. Adding a new crate requires concrete dependency or independent-build justification, which current evidence does not supply.

Reusable contract requirements:

| Contract | Required fields and invariants | Consumers |
| --- | --- | --- |
| `CommandDescriptor` | Stable namespaced ID, schema version, canonical spelling, aliases, typed grammar, visibility, effect class, target kinds, setting scopes, busy policy, cancellation model, required capabilities, help keys, compatibility disposition | Every domain, completion, help, CLI/ACP advertisement, external Desktop |
| `CommandInvocation` | Invocation ID, durable idempotency key when effects are retryable, command ID/version, typed arguments, explicit host/session/account target, expected revision, caller identity, negotiated capabilities, request scope | Domain services and transport adapters |
| `Availability` | Visible, callable, disabled reason, unsupported capability, safe public explanation. Separate advertisement from authorization. Do not expose hidden/internal names or secret policy/account state | Help, menus, ACP available commands, CLI introspection |
| `CommandOutcome` | Completed, accepted-with-handle, cancelled-before-effect, partially-applied, conflict, unsupported, rejected, failed. Include structured data, effect receipt, retryability, redacted diagnostics, display localization key | All result renderers and automation |
| `OperationHandle` | Owning authority, operation ID, event cursor, progress, terminal receipt, allowed cancellation states, reconnect lookup | Scheduler, artifact, transfer, provider refresh, clients |
| `CommandError` | Stable code, sanitized message, retry guidance, affected target/scope, committed effects, recovery handle. Human prose is not a machine protocol | Every adapter and service |

An idempotency key does not make every operation retryable. Record retention and replay semantics, tenant/authority scope, request hash matching, terminal receipt durability, and expiry. Never retry an irreversible action automatically after an ambiguous transport failure.

## Handoffs and real dependencies

| Milestone | Producer and artifact | Consumers that wait |
| --- | --- | --- |
| K1 | Track 01 descriptor schema, grammar, collision decisions, visibility policy and golden catalog fixtures | Domain descriptor authors in 02 through 08 |
| K2 | Track 01 compilable invocation/result/error/availability/event interfaces and protocol-independent conformance suite | Domain service implementations needing routing, target authority, cancellation, or async results |
| K3 | Track 01 qualified kernel, compatibility fixtures, schema export and crate graph | Track 09 convergence, then track 10 production adapters |
| Domain descriptor receipts | Tracks 02 through 08 supply typed handlers, ownership, capability predicates, error mappings and tests | Catalog completeness and root 09 |

K1 precedes final domain descriptor binding. K2 precedes executable domain command integration. Domain research, service extraction, fixtures, and internal business logic may run independently where they do not assume unpublished types. K3 cannot pass before all domain receipts exist, but receipts require K2, not the domain final K3-consuming qualification milestone. Track 09 may request contract revisions, which reopen affected K2/K3 gates. Track 10 is the single owner of shared legacy client adapters after convergence.

## Tasks and parallel lanes

1. Reconcile evidence and the command coverage ledger. For each spelling record identity, family owner, aliases, previous behavior per route, intended behavior, visibility, capability requirements, and migration disposition. Resolve `/reset`, `/continue`, `/color`, `/keybindings`, `/fast`, `/stats`, `/restart`, `/session`, `/remote`, disabled/removed names, and hidden internal names explicitly.
2. Define target authority and effect scopes before parsing side effects. A remote session ID must never become a local filesystem path. Local presentation state, server session state, provider account state, and installation state require different target types.
3. Freeze K1 with versioned grammar and compatibility examples. Do not import aliases by string equality. Preserve exact token boundaries, file paths, quotes, escapes, code fences, whitespace-bearing skill names, and deliberate leading-space escape behavior where contracted.
4. Implement K2 types, typed errors, availability projections, and operation lifecycle. Specify ordering, cursor replay, gap recovery, terminal outcome uniqueness, stale-revision handling, cancellation acknowledgement, and partial application.
5. Extract syntax/catalog/resolution logic into reusable modules after dependency verification. Keep descriptor content separate from parser mechanics. Dynamic skill/plugin/MCP providers contribute snapshots without owning built-in dispatch precedence.
6. Add catalog validation for duplicate IDs and aliases, invalid grammars, missing help/error schemas, unreachable handlers, incompatible hidden projections, and unowned descriptors. Produce deterministic JSON/schema exports for ACP, CLI and Desktop.
7. Accept typed domain handler receipts. Verify capability predicates against the same snapshot used for execution authorization, with server-side revalidation at effect time. Availability caches must not grant access.
8. Run kernel conformance and publish K3 artifacts. Track 09 resolves competing schema changes before track 10 updates all clients.

Parallel lanes are catalog/compatibility after evidence, contract DTOs after dependency review, parser extraction after K1, and conformance fixtures against each published schema. Each lane owns separate new files. One named track 01 integrator serializes `mod.rs`, Cargo manifests, shared exports, and generated schema updates. Existing `commands.rs`, remote dispatch, ACP, protocol request enums, and server lifecycle files are root-managed locks and are not edited concurrently by domain authors.

## Migration, rollback, and data scope

Ship an explicit schema negotiation policy and compatibility readers before new writers. Keep old command IDs and wire payload readers during the documented migration window. Track 09 must define the window from actual supported client/server versions, not an invented duration. Unknown required versions produce structured incompatibility, not model fallback.

The kernel owns no credential or transcript migration. It may persist operation receipts only through domain/runtime storage contracts. Catalog generations and compatibility policy must be reproducible. Rollback preserves new operation records and their versions, prevents old binaries from mutating unsupported data, and leaves an actionable recovery path. No downgrade silently discards receipts or reinterprets an in-flight command.

## Failure, cancellation, race, and security requirements

- Reject malformed, oversized, ambiguous, and unsupported typed input before effects. Never reinterpret rejected side-effecting commands as ordinary prompts.
- Revalidate host/session/account authority after capability changes and before commit. Handle deleted sessions, switched accounts, revoked credentials, disconnected hosts, and stale client revisions.
- Concurrent submissions with one idempotency key and identical bodies yield one effect and a shared receipt. Different bodies with the same key conflict. Cross-account or cross-host key reuse cannot reveal another user's receipt.
- Cancellation before an effect, cancellation racing a commit, and cancellation after completion have distinct results. A cancelled UI future must not claim a daemon operation stopped.
- Event replay is ordered per operation. Disconnect/reconnect cannot duplicate effects or terminal outcomes. Cursor expiry returns a snapshot/recovery contract.
- Hidden/internal command names, provider entitlements, credentials, absolute private paths, prompts and raw errors must not leak through unprivileged catalogs or diagnostics.
- Skill/plugin/MCP names are untrusted catalog content. Bound size and normalize display controls without altering identity. Resolve collisions deterministically, preserve provenance, and enforce trust before execution.
- Prompt text, completion insertion, parsed invocation, accepted work, and completed effect remain distinct observable events. A renderer cannot report success merely because dispatch returned handled.

## Per-client contract and production acceptance

| Client | Required production behavior and checks |
| --- | --- |
| Local TUI | Same descriptor IDs as help/completion, documented embedded-command compatibility, quote/path safety, accurate busy behavior, draft preservation and structured errors |
| Disconnected TUI | Local-only availability and cached data clearly marked. Server-owned commands fail before laptop mutation |
| Connected TUI | Typed target authority, capability refresh, progress/reconnect/cancel, no string drift between display and server |
| SSH | Presentation remains displaying-client local. Session/account/files effects target the named server. Unsupported routes cannot fall through to laptop handlers |
| ACP | Advertise only safe callable commands under negotiated capabilities. Preserve host-owned names, leading-space escape and unknown-command policy. Correlate outcomes/cancellation with prompt lifecycle |
| CLI | Deterministic noninteractive grammar, structured output/exit semantics, no implied consent from missing UI, operation lookup after disconnect |
| Server | Authoritative authorization, validation, idempotency and durable receipts. Network requests do not trust client availability |
| Desktop external repository | Published versioned schemas, capability/availability fixtures, operation/event/cancel contracts and compatibility test package. Actual external implementation and acceptance are release-blocking evidence |

Kernel acceptance must execute realistic contract fixtures across every supported client route in track 10 and the production topology in track 11. Parser unit tests alone cannot prove shared routing. Required scenarios include each collision, every descriptor/alias route, all terminal states, a future dynamic command, unsupported and hidden entries, transport loss after acceptance, stale authority, duplicate requests, event gap recovery, and version skew.

Existing source-read test evidence, not executed here: [registry checks](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/command_registry_tests.rs:1), [SSH matrix](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/input_dispatch.rs:846), [turn-preserving command results/errors](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/server_events/runtime_command_tests.rs:84), [ACP parser/advertisement](/Users/siavash/Projects/jcode/src/cli/acp/tests.rs:313), [bridge stale/absent capability transport fixtures](/Users/siavash/Projects/jcode/crates/jcode-harness-api-server/src/runtime_command_compat_tests.rs:28), and [executor ownership tests](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/runtime_commands.rs:925). Extend these around actual state changes rather than duplicating implementation assertions.

Authoritative child-fetched ACP v1 references: [slash commands](https://agentclientprotocol.com/protocol/slash-commands), [prompt turn](https://agentclientprotocol.com/protocol/prompt-turn), [initialization](https://agentclientprotocol.com/protocol/initialization). Dynamic command lists replace earlier lists, invocation remains ordinary prompt content, omitted optional capabilities are unsupported, and correctness-critical completion cannot depend on an unacknowledged notice. Pin schema revisions in fixtures before implementation.

Synthetic runtime checks use a task-owned `JCODE_HOME`, `JCODE_TEST_SESSION=1`, private socket, fixture credentials and task-owned workspaces. Identify the serving binary and daemon. Do not use shared user history or treat a new build as an active daemon deployment.

## Module/header policy and size gate

Every new or changed code file must begin with a purpose comment and an outbound module/file tree. Every extracted or reusable module also lists its inbound user file tree. Phase 00 owns the repository-wide metadata checker. Track 01 supplies its ownership/dependency manifest, compiler-visible module declarations and checked consumer map as the source of truth for its generated headers. The checker regenerates deterministic header trees, fails on stale/missing entries, rejects unowned paths, and reports graph cycles. Generated files identify their generator and source schema.

The child-measured corridor has these explicit extraction decisions, all existing adapter edits serialized under track 10 locks. Paths are repository-relative and exact baseline physical counts include inline tests.

| Existing file | Lines | Cohesive extraction and owner |
| --- | ---: | --- |
| `src/cli/acp.rs` | 2139 | ACP parser/executor, model waiters and output writer modules, track 10 |
| `src/cli/args.rs`, `src/cli/dispatch.rs`, `src/cli/commands.rs` | 1243 / 1622 / 3482 | Clap families, routing/bootstrap, in-process output/run/continuation modules, track 10 |
| `src/cli/ssh_transport.rs` | 1295 | Handshake/options, socket proxy and child lifecycle, track 07 then 10 adapter |
| `crates/jcode-tui/src/tui/app.rs`, `backend.rs` | 2799 / 1538 | App wiring/state ownership and backend runtime/pending correlation, track 10 |
| `crates/jcode-tui/src/tui/app/input.rs`, `commands.rs` | 4132 / 3614 | Prepared composer/skill routing and domain handler adapter families, track 10 |
| `crates/jcode-tui/src/tui/app/commands_dispatch.rs`, `state_ui_input_helpers.rs` | 626 / 1792 | Shared descriptor policy/catalog to track 01 protocol modules, native completion/undo/ranking and adapter tests to track 10 |
| `crates/jcode-tui/src/tui/app/remote.rs`, `remote/input_dispatch.rs`, `remote/key_handling.rs`, `remote/server_events.rs` | 2057 / 1125 / 2065 / 3499 | Reconnect queues, prepared slash/skill routing, command family adapters and scoped command settlement before turn rendering, track 10 |
| `crates/jcode-app-core/src/server/client_lifecycle.rs`, `runtime_commands.rs` | 3865 / 1152 | Explicit runtime request context and domain handler dispatch/test modules, track 10 |
| `crates/jcode-app-core/src/server/runtime_ssh_accounts.rs`, `runtime_ssh_host.rs` | 681 / 652 | Account parse/confirm/execute and bounded host file/config/maintenance modules, domain 08 with track 10 adapter lock |
| `crates/jcode-app-core/src/server/client_processing.rs`, `client_actions.rs` | 987 / 1195 | Cancellation lifecycle and continuation service modules, tracks 05/02 through track 10 locks |
| `crates/jcode-protocol/src/wire.rs`, `wire/events.rs` | 1087 / 1207 | Request/event families with stable reexports, track 10 serial protocol owner after 01/09 |
| `crates/jcode-harness-api/src/events.rs` | 689 | Runtime DTO family preserving public reexports, track 10 |
| `crates/jcode-harness-api-server/src/lib.rs`, `translate.rs` | 967 / 3474 | Capability probe/stream pump and runtime translation/correlation, track 10 |
| `sdk/typescript/src/client.ts`, `protocol.ts` | 1551 / 616 | Runtime control client methods and command DTO union/interfaces with stable index exports, track 10. Preserve handwritten schema parity, Rust source-reading paths and one-request/no-resubmission fixtures |
| `crates/jcode-sdk/src/client.rs`, `ssh.rs`, `native_ssh.rs` | 1752 / 984 / 648 | Runtime API methods, SSH transport and native handshake lifecycle, tracks 07/10 |

The scanner at 159 lines, input key dispatch at 264, protocol IO at 264, ACP configuration at 221, prompt content at 104, CLI SSH at 420, specialist runtime at 493, runtime SSH loops at exactly 500, session SSH at 175, public requests at 408, runtime DTO at 49 and bridge control replies at 71 do not require arbitrary splitting. Changed headers can push a boundary file above the limit and must trigger reassessment. Full ACP waiter/cancellation and SDK transport responsibilities were traced in the source-closure report. Preserve key/pin validation, process ownership and single-event-reader semantics while extracting. This ledger is an inspected corridor, not a claim that the entire Agent/provider/tool closure has been reviewed.

K-R3 must enumerate every additional affected transitive file over 500 physical lines. Each row needs current count, cohesive responsibilities, proposed extraction, owner, inbound/outbound consumers, and acceptance checks. Extract coherent parser, catalog, transport adapter, result rendering, lifecycle and service responsibilities into modules of at most 500 lines wherever cohesion permits. No blanket exemption for pre-existing large files. Any exceptional indivisible fixture needs a checked reason and a specific validation owner. Header lines count toward the limit. Recount after extraction and after generated metadata updates. Do not replace one large dispatcher with a new large registry or service module.

## Completion gates and later artifacts

K3 requires closed K-R1 through K-R3, complete family/spelling dispositions, verified acyclic dependencies, all changed/new headers, physical-line/extraction ledger, contract fixtures, catalog validation, cancellation/error documentation, migration/rollback tests, and domain handler receipts compiled against K2. Those receipts do not require final S3/U3/domain qualification, avoiding a K3↔domain-final-gate cycle. Domain final suites consume K3 after the receipts are supplied. Missing real runtime coverage remains a blocking track 10/11 acceptance gate.

Hand track 09 the schemas, ID/alias ledger, compatibility decisions, dependency graph, ownership/lock register, domain receipt matrix and unresolved decisions. Hand track 10 adapter mappings and route fixtures. Hand track 11 failure/race/security scenarios and provenance rules. Hand track 12 compatibility support, rollback instructions, generated contract artifacts, external Desktop acceptance requirements, and release documentation. No essential test, error path, documentation or extraction requirement is deferred beyond production release.
