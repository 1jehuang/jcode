# Phase 09: contract convergence and compatibility decisions

Execution mode: serial barrier
Depends on: phases 00 through 08 complete their domain handoffs
Produces: one versioned contract release, one command disposition registry, approved migration and rollback contracts

This phase brings independently developed domain modules together before clients adopt them. Domain work uses provisional interfaces and explicit upstream milestones. This phase must never be a prerequisite for a domain handoff that it itself waits on. It is a convergence gate, not permission to postpone hard product decisions or required backend implementation.

## Product outcome and entry gate

Every audited command report in [command ownership](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/command-ownership.json) has one delivery owner, a complete contract and a production disposition. A matching name is insufficient. Entry requires the kernel, session, policy, extension, workflow, artifact, connection and presentation owners to deliver working modules and their domain qualification evidence. The [audit](/Users/siavash/Projects/jcode/docs/audits/slashcommands/README.md) supplies the baseline questions, not proof that the new product already behaves correctly.

Freeze these artifacts together:

- Canonical names, explicit aliases, accepted arguments, parse errors, completion and discovery behavior, user versus model invocation, hidden/removed/internal states, client capability and availability reasons.
- State ownership, authority, session/workspace/account identity, request identity, expected revision, policy evidence, cancellation semantics, busy-state policy and result/event shapes.
- Storage/protocol schema versions, compatibility ranges, migration ordering, rejected downgrade cases, rollback behavior and partial-commit recovery.
- Direct module dependencies, ownership and inbound consumers. The graph must remain acyclic and comply with [phase 00](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/00-code-modularity-and-engineering-standards.md).

Every unresolved factual question from a child investigation becomes a named closure item with an evidence source and executable acceptance check. It blocks the relevant contract freeze. An untested cloud eligibility condition is not resolved by guessing its value. A proposed adapter is not verified because its Rust trait compiles.

## Required compatibility decisions

Use these default product decisions as the proposed contract. Before freeze, validate them against actual handlers, persisted settings, recorded usage of legacy forms and representative migration fixtures. Record any changed decision in the same release contract. Do not leave ambiguous names for implementation agents to decide independently.

| Name or behavior | Harmonized product contract | Existing Jcode behavior preserved through |
| --- | --- | --- |
| `/clear`, `/new` | New resumable conversation, optional title for the old one | Current session-reset implementation behind transactional service |
| `/reset` | Keep provider usage-reset review as the Jcode contract. Explain Claude's fresh-session meaning in compatibility help | Existing explicit confirm/cancel quota action. Do not turn bare reset into a paid or destructive effect |
| `/resume <id or name>` | Resume one identified historical or active conversation with ambiguity handling | Existing picker and CLI loader |
| `/continue` | Preserve current cross-session continuation until a deliberate compatibility mode is selected | `/resumeall` and `/resume-all` remain explicit cross-session forms. Compatibility mode must be saved, visible, reversible and consistent across clients |
| `/color` | Preserve palette configuration by default. Offer session prompt color through a named subcommand and compatibility mode | `/colors` for the palette, with scope reported before persistence |
| `/diff` | Add a change-review view with explicit target/base. Preserve rendering settings as `/diff display ...` | Existing saved display preference migrated without changing it merely by opening a viewer |
| `/memory` | Instruction/memory browser and explicit feature controls, with disambiguated subcommands | Existing on/off/status behavior through parsed subcommands, never toggled by opening a browser |
| `/agents` | Unified manager with separate instruction profiles, role models and executable subagent definitions | Existing picker sections and saved session snapshots |
| `/keybindings` | Explicit editor and diagnostics actions in one view | `/keys` for conflict diagnostics, migration of existing refresh/rescan forms |
| `/stats`, `/usage`, `/cost` | Clearly labeled usage and analytics views, with provider/account scope | `/productivity` and `/wrapped` keep report generation. Bare queries cannot publish or create a shareable artifact |
| `/plan` | Enforced planning state plus the existing plan card and approval handoff | Prompt-only planning cannot claim enforcement before the policy implementation passes tests |
| `/fast` | Provider-specific service tier with actual billing, model and persistence semantics | Existing provider controls and explicit default/session scope |
| `/restart`, `/update`, `/reload` | Separate current-binary restart, selected-channel update and client/server reload, with precise aliases | Existing lifecycle actions retained through explicit subcommands and documented compatibility settings |
| `/btw` | Side-question contract with explicit context and transcript retention rules | Preserve the existing conversation-clone/new-terminal action through an explicit `/fork` or `/btw fork` form. Migrate deliberately to transient side-question presentation |
| `/session`, `/remote` | Session picker and remote exposure remain distinct Jcode actions | Current session navigation. Claude cloud-link aliases receive a compatibility explanation and a named link/QR action |
| Embedded built-ins | Completion may work within prose. Execution requires an unescaped command at message start in harmonized mode | Legacy mode is explicit, tested and migratable. It cannot silently reinterpret imported prose |
| Skill chains | Bounded leading skill stacking with deterministic common/trailing argument semantics | Single skill invocation and file-path guards. Built-ins are not split as arbitrary skill chains |
| Removed and internal commands | Deterministic compatibility guidance, explicit model-only or host-only invocation where required | No dormant vendor endpoint is enabled merely because the name was found in a binary |

Vendor-only account purchases and entitlement programs need a complete adapter contract: capability discovery, supported account types, read-only state, effect preview, confirmation, error mapping, idempotency and revocation. When the vendor provides no usable API, return a truthful unavailable reason and a supported account-settings destination. This is a defined product boundary. It cannot be used to leave provider-neutral artifact hosting, durable workflows, sandbox enforcement or other required product features unbuilt.

## Shared types and ownership

The module names below are proposed contract roles. Bind each to the actual crate/module selected by phases 01 through 08 before freeze. Do not create a second version of a type because names differ between draft plans.

| Contract | Exactly one owning phase | Required invariants |
| --- | --- | --- |
| Command descriptor, invocation and result envelope | 01 | Stable identity, grammar, client capability, explicit state owner, versioned error/result/event contracts |
| Session reference and revision | 02 | Expected revision, atomic commit or explicit failure, model/context identity, no optimistic durable-success claim |
| Policy context, action intent and admission receipt | 03 | Principal/host/workspace/action binding, expiry/revocation, one-use or bounded lease semantics, child attenuation |
| Extension contribution and invocation preparation | 04 | Provenance, snapshot epoch, conflict/precedence, policy checked before executable expansion |
| Durable run reference and effect receipt | 05 | Run revision, lease fencing, event cursor, idempotency scope, cancellation terminality and external reconciliation |
| Artifact reference and access grant | 06 | Immutable content revision/hash, tenant and ACL epoch, export and deletion/retention receipts |
| Connection reference and remote handoff | 07 | Principal/provider/endpoint, opaque secret reference, grant scopes/revocation epoch, source revision and target ownership |
| Preference/provider view and control request | 08 | Session/account/provider identity, requested versus effective scope, stale-result rejection, availability truthfulness |

No bearer credential appears in a transcript, exported artifact, diagnostic event, worker message or compatibility manifest. A serialized `SecretRef` is not permission to retrieve a credential. Admission occurs at the actual effect owner after current policy, grants and authority are checked.

## Work packages

1. Assemble a complete command ledger from all 149 reports, dynamic extension contributions and preserved Jcode-only commands. Include the exact discovery, parsing, effect and persistence contract for each client. Explicitly assign supplemental Jcode capabilities from [the reverse map](/Users/siavash/Projects/jcode/docs/audits/slashcommands/09-jcode-capabilities-to-reuse.md).
2. Replay a common fixture corpus through each domain parser/service and compare requested behavior, actual state transitions, errors and events. Include quoted paths, Unicode, empty input, duplicate aliases, hidden names, disabled skills, stale catalogs and arguments containing slash-like content.
3. Reconcile type duplication and dependency direction. Extract shared immutable value types once. Domain executors depend on ports and values, not on a TUI `App` or an ACP host implementation. Storage and external effects each have one owner.
4. Freeze command collisions and migration choices. Preserve saved preferences and prior operation identity. A mode switch is a transaction with a readable preview and a reversible setting, not a silent reinterpretation on upgrade.
5. Freeze compatibility negotiation across current/previous clients and servers. Unknown fields are handled by versioned rules. Unknown effectful commands fail clearly rather than becoming ordinary model prompts.
6. Freeze schema and migration rehearsals, including cross-version readers, partial migration rollback, explicit irreversible boundaries and restoration from backup. Missing companion-client/service implementations block their claimed support.
7. Publish the generated descriptors, reference documentation, golden fixtures and machine-readable schema as one reviewable contract artifact. Record source and build identities for all participating modules.

## Concurrency and file ownership

One integration owner controls shared contract files, canonical descriptor manifests, compatibility matrices and release schema versions during this barrier. Domain specialists can fix their own adapters or modules in parallel after receiving a concrete failing fixture. They cannot independently change shared schemas or alias choices. Re-run only affected qualification plus the contract corpus after each accepted change.

Every touched source file follows the phase 00 top purpose-comment rule, outbound module/file tree and inbound consuming tree requirements. Every file over 500 physical lines has a recorded extraction assessment with actual consumers and an explicit owner. Removing duplication is preferred to wrapping the old monolith in a new abstraction.

## Acceptance and exit gate

Exit requires zero unmapped commands, contradictory aliases, duplicate effect owners, unresolved schema collisions, dependency cycles, unexplained availability differences or essential deferred work. Every supported client has a binding contract and representative domain-service evidence through prepared adapters or transport fixtures. Final authoritative client cutover remains phase 10. Pure mocks cannot close domain effect or persistence requirements. Required missing vendor APIs are classified with exact documented limits and a complete unavailable response.

Deliver the signed-off versioned contract bundle, module graph, command ledger, migration matrix, factual-unknown closure register and reproducible contract results to [phase 10](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/10-client-adoption-and-transactional-migration.md). Product implementation is not accepted for release by this planning document. Actual evidence is required at execution time.
