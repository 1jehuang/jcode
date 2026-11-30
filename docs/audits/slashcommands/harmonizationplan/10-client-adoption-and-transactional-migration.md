# Phase 10: client adoption and transactional migration

Execution mode: serial barrier
Depends on: phase 09 contract release
Produces: all supported clients using the shared command system, migrated durable state, proven upgrade/downgrade behavior

This phase adopts the frozen domain services across the real application. Adapter preparation can happen within phases 01 through 08. Switching authoritative routes, migrating data and removing duplicate dispatch happen in a controlled sequence here. One integration owner owns cutover files. Domain agents implement targeted fixes behind the agreed ports without creating independent dispatch tables.

## Required client and effect matrix

For every descriptor, generate a matrix covering local in-process TUI, connected TUI, reconnect/disconnected state, SSH presentation and host execution, ACP, native CLI, harness/SDK, gateway/web clients and Desktop/mobile companion clients. State where parsing happens, where policy is evaluated, where an effect runs, who persists it, and how the result is acknowledged.

A client may lack a presentation capability, such as interactive terminal setup. It must provide the declared text response or explicit unavailable result. Required provider-neutral product behavior cannot be dropped from a client merely because its old implementation lacked a handler. Account and platform capability filtering is evaluated by the authority owning the action, then rendered consistently by clients. Do not trust a hidden menu as an access-control boundary.

| Adapter concern | Required integration behavior |
| --- | --- |
| Discovery/help/completion | One descriptor version and availability snapshot. Explain disabled or unsupported states without leaking secret names or other tenants |
| Parse and literal text | Exact token boundaries, escaped input and paths, deterministic skill stacking, compatibility-mode semantics, host-owned versus Jcode commands |
| Identity and authority | Bind command to explicit session, account, host and expected revision. Never resolve a remote ID against local storage |
| Busy and cancellation | Declared immediate/deferred/interrupt behavior, stable request identity, cancellable wait, no lost drafts/images, late results ignored or reconciled |
| Persistence | UI success follows an authoritative receipt. Optimistic presentation is marked pending and rolls back on failure |
| Events and reconnect | Ordered/resumable event cursor, snapshot reconciliation, duplicate suppression, bounded queues and explicit overflow handling |
| Version skew | Capability negotiation before sending new shapes, predictable unsupported result, no blind fallback to model execution |
| Transport failure | Distinguish rejected, accepted-running, committed, unknown and canceled outcomes. Reconcile unknown effects before retrying |
| Companion clients | Versioned request/acknowledgement and current authority validation. Launching an app alone does not prove continuity |

The baseline routes and discrepancies are documented in the child [command-kernel research](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/command-kernel.md), [session/provider research](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/session-provider-services.md), and [connected-service research](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/connected-services-artifacts.md). Their source observations must be reconciled against the exact implementation revision at execution time.

## Modular adapter structure

Use the actual crate placements frozen in phase 09. The tree below defines responsibilities, not an assertion that these files exist today.

```text
command contract package
├── descriptors and schemas, owned by phase 01
├── immutable invocation/result/error types, owned by phase 01
└── generated discovery/reference/fixture artifacts
client adapters
├── tui
│   ├── composer_parse.rs
│   ├── command_presentation.rs
│   ├── request_lifecycle.rs
│   └── reconnect_reconciliation.rs
├── acp
│   ├── command_discovery.rs
│   ├── invocation_bridge.rs
│   └── progress_and_result.rs
├── cli
│   ├── argument_bridge.rs
│   └── structured_output.rs
├── harness_sdk
│   ├── capability_handshake.rs
│   └── command_client.rs
└── companion
    ├── continuation_protocol.rs
    └── launch_acknowledgement.rs
authoritative runtime
├── admission and identity validation ports
├── domain-service router
├── event journal publication
└── acknowledgement and reconciliation
```

Adapters render and transport typed requests. They do not duplicate session reset, policy evaluation, provider changes, scheduling or account redemption. A shared parser is not permission to import TUI state into a lower-level crate. Each first-party file has the top purpose/outbound tree required by [phase 00](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/00-code-modularity-and-engineering-standards.md). Shared and extracted files also have verified inbound consuming trees. Existing adapter files over 500 physical lines require a complete reusable-extraction assessment and are split along cohesive request, presentation, protocol and domain boundaries before extension where extraction improves the design.

## Integration sequence

1. Build and install real domain-service adapters on an isolated socket, task-owned data directory and test session store. Record client/server/service binary identities. A new binary on disk is not a runtime test if the shared daemon serves old code.
2. Introduce descriptor-driven discovery and capability negotiation on every transport while old execution remains authoritative. Shadow only pure parsing, validation and read-only queries. Never dual-execute writes, purchases, reset redemption, publishing, worker launch or scheduling.
3. Migrate authoritative server execution to typed domain commands with policy, state ownership and receipts. Keep legacy wire names behind a versioned compatibility adapter with the same effect owner. Explicit string-extension commands are mapped rather than lost during enum conversion.
4. Adopt connected TUI and native CLI. Test session switching, pending requests, attached workers, queued input, drafts and images. Match each acknowledgement to the originating identity and revision before UI mutation.
5. Adopt local TUI and disconnected paths. Route stateful commands through the supported authority. If local execution is intentionally supported, bind the same domain implementation and storage contract. Losing connectivity must never redirect remote work to the laptop.
6. Adopt SSH presentation/host separation. Recheck trust and path boundaries at the host. Clipboard, terminal configuration and display preferences retain explicit client ownership. Export and file-open operations identify the executing host and destination.
7. Adopt ACP and harness/SDK. Advertise only supported descriptors and installed extension contributions, with dynamic refresh publication. Separate host-owned commands, literal prompt escape and agent-side commands. Every effectful command requires explicit capability negotiation and a typed result.
8. Complete actual Desktop, gateway/web and mobile companion work packages. Verify request receipt, account/host identity, draft/artifact transfer, ownership epoch and revocation. Missing repository access or an unimplemented companion acknowledgement blocks that platform's release gate. It is not satisfied by a CLI launcher test.
9. Perform durable-state migration with backup, journal, checkpoints and compatibility readers. Migrate aliases/preferences without changing their prior meaning silently. Keep active run, artifact and handoff identifiers stable or record their explicit mapping.
10. Switch one authority at a time, run the acceptance matrix, remove shadow paths and retire duplicate parsers/help lists/handlers after reference and coverage checks. Publish reference documentation and compatibility guidance from the frozen descriptors.

## State migration and rollback

Cover session history, titles/bookmarks, prompt history, drafts/attachments, checkpoints, compaction provenance, provider conversation state, settings scopes, extension overrides, account references, grants, durable jobs, event cursors, artifact revisions/ACLs, remote handoffs and command compatibility mode. Every collection has one migration owner and one reversible version transition or a documented restore procedure.

Use stable-inode locks or the storage engine's actual transaction primitive. An atomic rename of one JSON file is not a transaction across multiple records. Include a migration manifest with source version, target version, hashes/counts, checkpoints and outcomes. Preserve unknown fields that the compatibility contract requires. Corruption and unsupported newer schemas are quarantined with a useful recovery path, not silently reset to defaults.

If a process crashes after a remote effect and before a local acknowledgement, reconcile its idempotency key and provider receipt. Rollback restores a compatible reader and recorded state. It does not attempt to undo an email, payment, public publication, pushed commit or other external effect by replaying the old command. Do not reuse a stale policy grant when resuming after rollback.

## Required acceptance workflows

Run each supported client through create conversation, title/clear/resume/branch, model/effort change, context inspection/focused compaction/rewind, export/copy, skill/plugin/MCP invocation, planning and denied writes, worker detach/reattach/cancel, recurring schedule, review/PR workflow, artifact creation/edit/publish/revoke/delete, account status and remote/Desktop/mobile continuity. Use controlled real backends and explicit fixture accounts for external effects.

For each workflow inject response loss, duplicate submit, stale revision, account switch, model switch, session switch, revocation, disconnection, daemon restart, partial disk write, full disk, permission denial, clock skew, malformed extensions and version skew. Validate durable state and external receipts, not only UI strings. Test concurrent clients editing the same session and artifact. Confirm cancellation cannot report success while a detached effect continues without a visible reconciled status.

TTY/SSH checks include narrow Unicode terminal-cell widths, nonwrapping chrome, screen-reader/text output, keyboard/clipboard limitations and file destinations. Use the existing info-widget limit-bar convention for usage indicators. Sensitive fields are redacted in all logs and diagnostics without destroying correlation identities.

## Exit gate

Every advertised command executes through the frozen contract in its supported clients. Unsupported contexts receive the correct explicit result. All required companion clients and services pass integration. Migrations and rollback work with the previous supported release. There is no duplicate effect execution, silent data loss, stale authority, split descriptor registry or unreviewed large-file/header exception.

Deliver integrated build identities, per-client evidence, migration/restore receipts, updated module graph, compatibility reference and test datasets to [phase 11](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/11-production-qualification.md). Essential missing integrations block this gate.
