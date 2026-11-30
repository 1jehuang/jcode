# 06. Artifacts, design, and publishing

## Product outcome and execution order

Deliver an account-owned artifact product with local creation, gallery, immutable revisions, safe previews, concurrent editing, private publication, sharing and revocation, sandboxed runtime capabilities, export/import, recovery and deletion. Design, slides, whiteboard and motion are supported authoring experiences over the same object service. Hosted storage, consent, runtime and all-client adoption are essential release work. A Markdown panel or generated file alone cannot satisfy publication.

This track runs beside domains 01 through 08 for schema design, isolated storage adapters and authoring content. Integration has blocking milestones below. Root phase 09 freezes contracts and shared-file ownership, phase 10 adopts every client and migrates data, phase 11 proves production workflows, and phase 12 deploys and rehearses rollback. No essential functionality is left for a later product.

Evidence is the [prior artifact audit](/Users/siavash/Projects/jcode/docs/audits/slashcommands/05-bundled-workflows-and-artifacts-map.md), its individual command reports, and the child [connected-services/artifacts report](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/connected-services-artifacts.md), inspected 2026-11-30 at `27477f0df7`. The prior source audit identifies `005fcbb160`. These are static observations, not successful hosted, Desktop or mobile runtime tests. Large modules were inspected at relevant complete functions, not exhaustively through every callee.

## Command ownership and disposition

| Owned family | Production disposition |
| --- | --- |
| `/artifacts`, `/artifact-capabilities` | Account/local gallery and a versioned capability reference generated from actual supported runtime APIs. Distinguish local draft, uploaded private version, published share and live runtime. |
| `/artifact-design` | Retain internal renderer guidance with audited userInvocable:false. It is not a public slash-menu entry or a way to bypass consent. |
| `/artifact-diagramming`, `/dataviz` | Original versioned guidance over reusable diagram/chart validators and local/hosted preview. Preserve source, accessible labels and reproducible data provenance. |
| `/design`, `/design-consent`, `/design-revoke` | Jcode-native artboards, templates, asset import/export, consent inspection and revocation. Trusted user action owns grant creation. Model-origin text cannot authorize sharing or runtime access. |
| `/design-login`, `/design-sync` | Explicit Jcode/service adapter with account and destination binding, user-origin sync admission and conflict handling. Do not claim standalone Claude Design account compatibility. Audit records a scheduled standalone shutdown on 2026-12-14, so revalidate external contracts before offering that integration. Jcode authoring and sync remain required. |
| `/slides`, `/whiteboard`, `/motion` | Shared artifact object model with kind-specific document schema, preview, templates, editing and portable export. Motion requires actual runtime/rendering and bounded asset pipeline. Terminal/IDE can author and export; advertise preview only where the client supports it. Audited vendor motion is host-only and excludes terminal/IDE, which is not a restriction to copy blindly. |
| panel, legacy side_panel, applet tools and file output | Reuse focused existing adapters. Keep local viewer identity separate from hosted ArtifactId. Legacy model-hidden tool remains internal compatibility with enforced policy. |
| `/export`, share/publish actions | Phase 02 owns transcript selection/export, domain 06 owns artifact bundle/export/publish. Shared K1 descriptors disambiguate targets. Shared privacy domain 07 owns account-wide export/deletion receipts. |

Exact source evidence and installed gates remain in [artifacts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/artifacts.md), [design](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/design.md), [slides](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/slides.md), [whiteboard](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/whiteboard.md), [motion](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/motion.md), and [internal artifact-design](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/artifact-design.md). Phase 00/09 reconciles every canonical ID, alias, hidden flag, user/model invocation and host requirement. Internal/disabled routes never leak through help, completion, tool schemas, ACP, remote discovery or suggestions. Invocation enforces the same capability snapshot and returns typed unavailable reasons instead of prompt fallback.

## Verified current paths and limits

Panel call chain is [PanelTool](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/panel.rs:55) → [SidePanelTool](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/side_panel.rs:82) → [base persistence](/Users/siavash/Projects/jcode/crates/jcode-base/src/side_panel.rs:17) → bus → [session-filtered fanout](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_lifecycle.rs:761) → wire/history → [TUI event consumer](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/server_events.rs:2538). [History hydration](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_state.rs:882) restores local state. Panels are session-local Markdown/PDF. `side-panel://` is an output identifier, not authenticated hosting. [write_page](/Users/siavash/Projects/jcode/crates/jcode-base/src/side_panel.rs:216) writes content then index without atomic version CAS. Linked-file metadata hashes are refresh hints, not cryptographic content identity. [Delete](/Users/siavash/Projects/jcode/crates/jcode-base/src/side_panel.rs:156) leaves linked originals and can ignore managed-file removal failure. Close does not establish account deletion. [Snapshot types](/Users/siavash/Projects/jcode/crates/jcode-side-panel-types/src/lib.rs:92) lack tenant/ACL/immutable version/grant fields.

Applet chain is [AppletTool](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/applet.rs:240) → [local applets repository](/Users/siavash/Projects/jcode/crates/jcode-base/src/applets.rs:16) → [AppletState fanout](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_lifecycle.rs:770). Action goes through [AppletAction request](/Users/siavash/Projects/jcode/crates/jcode-protocol/src/wire.rs:364) → [server action handler](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_actions.rs:136) → state publish and waiting tool/live turn. The repository has process mutex, bounds, revisions and patch validation, but omitted base revision defaults to current and set_state does not increment revision. This is not multi-user hosted CAS. The action handler does not bind its separate source/action payload to a stored button in the inspected body. Fix action authenticity and target-session authorization before reuse.

[Agent manifest](/Users/siavash/Projects/jcode/crates/jcode-applet-types/src/agent.rs:14) grants OpenUrl, Clipboard, SendPrompt, StartChat and Html by default. [Validation](/Users/siavash/Projects/jcode/crates/jcode-applet-types/src/validate.rs:96) checks declaration/size/assets/actions. It does not prove actual Desktop WebView sandbox/CSP/message enforcement. [MCP resource conversion](/Users/siavash/Projects/jcode/crates/jcode-base/src/applets.rs:266) reuses document validation, but MCP HTML remains untrusted. Reuse typed view, patch and validation modules while introducing per-user consent and revocable runtime grants.

[WriteTool](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/write.rs:56) → tracked file history is separate local output, not a hosted gallery. [Legacy client projection](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/client_writer.rs:9) strips unsupported PDF bytes and projects compatible Markdown. Preserve this negotiated behavior. Current [cloud archive](/Users/siavash/Projects/jcode/src/cli/cloud_move.rs:586) omits panels/applets, and [local-only warning](/Users/siavash/Projects/jcode/src/cli/cloud_move_arrival.rs:118) lists background tasks only. Domain 07 must adopt an explicit artifact transfer manifest.

No hosted artifact gallery/version/CAS/share/consent/runtime service is established in these inspected paths/types. Hosted account/backend counterparts exist outside this checkout and must be inspected at their actual revision. This bounded finding does not claim no external service exists anywhere.

## Proposed modules and reusable ownership

```text
crates/jcode-artifact-types/src/
  lib.rs                  exports and negotiated schema versions
  descriptor.rs           object identity, kind, provenance, ownership
  version.rs              immutable manifest, digest, CAS mutation
  acl.rs                  grants, audience, consent and revocation epoch
  runtime.rs              capability roster and bounded action envelopes
  transfer.rs             export/import/continuation manifests
  retention.rs            deletion, recovery and retention receipts
crates/jcode-base/src/artifacts/
  mod.rs                  shared local object service
  repository.rs           transactional draft/version index
  blobs.rs                bounded content-addressed storage
  migration.rs            panel/applet import and compatibility projection
  transfer.rs             archive validation and linked asset materialization
crates/jcode-app-core/src/artifacts/
  mod.rs                  authoritative application handlers
  mutations.rs            expected-version and idempotency admission
  publication.rs          private publish/share/revoke workflows
  runtime.rs              policy-bound runtime broker
  gallery.rs              owner/tenant-filtered paginated queries
  authoring/{mod,design,slides,whiteboard,motion,diagrams,dataviz}.rs
  exports/{mod,bundle,portable,preview}.rs
hosted artifact service companion repository
  contracts/              same generated wire fixtures
  objects/                tenant index, CAS pointer and immutable versions
  storage/                private blobs, upload leases and orphan collector
  sharing/                authenticated read and revocation
  runtime/                isolated execution and connector broker
  retention/              delete/restore/backup/legal-hold workflow
Desktop/mobile/web companion repositories
  artifact adapters       gallery, conflict UX, grants and viewer isolation
```

Domain 06 owns object and authoring semantics. Storage/platform owners own hosted persistence/deployment, domain 03 owns policy/sandbox, domain 04 owns connector/SecretRef isolation, domain 05 supplies durable run/effect receipts, domain 07 supplies service identity/transfer/account privacy. Existing panel, applet, renderer, file-history and PDF projection code are consumers/adapters, not places to accumulate the whole product. Types stay below app-core. No dependency from app-core into TUI or Desktop.

Every new/changed code file starts with purpose and an outbound module file tree. Reusable extracted modules also include an inbound consuming tree. Root's machine-readable module map and CI validator must verify both against imports/declared consumers and update them with each extraction. Apply this to tests/scripts and companion code. Prefer cohesive modules of at most 500 lines. If a file must remain larger, full inspection and a specific extraction/retention decision are required. Do not split arbitrary line chunks or create a generic object-service god module.

## Contracts and detailed work packages

| Milestone | Required deliverable | Blocking handoffs |
| --- | --- | --- |
| A06-01 | Versioned ArtifactDescriptor/Version/Mutation, ACL/ShareGrant/Consent, RuntimeCapabilityGrant, TransferManifest, RetentionPolicy and RecoveryReceipt. Golden error/version/conflict fixtures. | K1/K2 descriptors/results, S1 SessionRef/TranscriptSelection, P03-01 policy, E04-01 extension identity. Exports to C07 transfer, W05 evidence and root09. |
| A06-02 | Transactional local repository, immutable blob manifests, managed/linked-file import, bounded MIME-aware preview, migration receipts and old-client projections. | A06-01, storage atomic writer, S2 session transaction. |
| A06-03 | Hosted tenant object store, paginated gallery, conditional mutation, finalized-upload commit, authentication and private default, quotas/backup/restore. Deliver actual service, infrastructure and deployed test environment. | A06-01, C07-01 identity/service capabilities, P03-02/03. Storage/backend owner assigned at M0; phase09 confirms the completed deployment and compatibility contract. |
| A06-04 | Private publication, audience preview, owner/editor/viewer ACL, expiring links, public update consent, org policy, grant revocation and CDN/cache enforcement. | A06-03, P03-02/03/05, W05 effect/outbox receipts. |
| A06-05 | Runtime API reference and real sandbox: connector/model/storage/upload/download/network broker, per-grant budgets, secret isolation, action binding and active revocation. | A06-03/04, P03-04 actual containment, E04-03/04 connector invocation and SecretRef, C07 authoritative entitlements. |
| A06-06 | Design/slides/whiteboard/motion document models, versioned template discovery/cache, accessible editing, portable export, asset/font/media handling and renderer fixtures. Dataviz/diagram guidance reuses validators. | A06-02/05 for interactive content. Authoring schemas/content can develop in parallel against A06-01. |
| A06-07 | Cloud move/return/fork/group import-export integration, grants excluded or re-admitted, privacy export/delete/recovery and all-client adapters. | A06-02 through06 and C07 continuation for pre-cutover domain integration. Root09 freezes the completed transfer contract; phase10 owns final shared dispatch edits. |
| A06-08 | Actual two-account sharing, stale edit, runtime attack, offline/recovery, Desktop/mobile/client-skew, load and deletion qualification. | Implemented artifact and continuation services, K3 and real isolated service identities for pre-cutover domain qualification, independent of09/10. Phase11 repeats all-client workflows after phase10 and supplies phase12 deployment evidence. |

Root locks cover protocol/wire/events, panel/applets types/repositories, Registry capability gate, server lifecycle/actions/history, cloud archive, client event consumers, manifests and migrations. Domain modules can proceed separately, but shared files change only under the root collision ledger. Update root Cargo.toml/Cargo.lock and affected crate manifests together. Hosted and companion package manifests, lockfiles, infrastructure schema migrations, CSP and generated contract fixtures belong in the same reviewable dependency change. Select and qualify storage before domain implementation under M0 ownership. Phase09 freezes the implemented choice with native API semantics, region/residency, encryption, quota, cost and restore evidence. Do not silently assume S3 and R2 adapters behave identically.

## State, race, runtime and network contracts

Object IDs are opaque tenant-scoped identities. Versions are immutable cryptographic manifests with parent version, actor, provenance, schema and runtime versions, content/asset hashes, MIME and sizes. ETag is a storage concurrency token, separate from content digest. Mutation requires expected version, idempotency key and authority context. Finalize blobs before atomic metadata-pointer commit, and garbage-collect unreferenced uploads only after a recoverable lease window. Conflicts return current version and recoverable draft, never unconditional overwrite. Missing blobs, partial uploads, corrupt index and disk-full are visible errors with repair receipts.

Publication states are Draft, Uploading, PrivateReady, Publishing, Published, Revoking, Revoked, DeletePending, RecoverableDeleted and Purged. A durable receipt distinguishes each accepted request from completed effect. Cancel before commit leaves a local draft or expires its upload lease. Cancel after public effect triggers explicit compensating revocation rather than pretending publication never occurred. Restart resumes from journal/outbox and reconciles uncertain service replies. Old clients negotiate schema/kind/runtime versions and cannot silently strip required grants or overwrite unfamiliar fields.

ACL checks apply to metadata, blobs, thumbnails, exports, runtime calls and history. Private default, tenant-scoped object lookup and least-privilege owner/editor/viewer are mandatory. Public sharing and public updates require trusted user-origin admission bound to audience, version and policy epoch. Revocation invalidates active runtime and authenticated reads under P03-03. Presigned URLs are bearer access and reusable until expiry, so use a proxy or explicitly bounded TTL plus cache invalidation to meet the advertised revocation deadline. Application ACL is not bucket ACL.

Runtime HTML uses isolated origin, restrictive CSP/sandbox, verified message source/origin/instance/version/action binding and no ambient credentials or local-file access. Manifest declaration requests permission and does not grant it. Brokers enforce per-operation resource/network/connector scopes, expiry, ACL epoch, budgets and fresh policy admission for external effects. Block SSRF/private-network pivots, traversal, unsafe MIME/polyglots, oversized/decompression payloads and cross-tenant IDs. Pin/sanitize templates and assets with provenance and licensing records. Offline previews can read permitted local cached versions, but new external effects wait for current authorization. Revoked grants cannot be resurrected by stale cache or restart.

Bound content, asset counts, PDF and Markdown bytes, snapshot events, upload concurrency, renderer CPU/memory/time, export duration and runtime requests. Apply backpressure and per-tenant fairness. Large blobs use streaming/reference transport rather than repeated base64 snapshots. Renderer crashes and slow viewers cannot block server command processing. Connection loss retains unsent draft and reports publication status accurately.

## Client and companion matrix

| Client | Required behavior |
| --- | --- |
| Local/attached TUI | Create/list/edit versions, Markdown/diagram/PDF/file previews, conflict and publication consent, explicit links to supported interactive viewer, resume result cursor. No unsupported active runtime claim. |
| SSH/headless/CLI/SDK | Host-correct file resolution, typed artifact IDs, export/publish/status/cancel, structured conflict and grant results. Never open a remote server's browser while implying laptop display. |
| ACP/IDE | Negotiated artifact descriptors and safe preview/open adapter, version/CAS, unsupported renderer reason, same server authorization. Current ACP flags PDF/inline false, so real adoption is required. |
| Desktop | Separate repo companion must implement gallery, actual WebView/CSP/origin/action enforcement, PDF/assets, runtime broker, capability prompts, conflicts, revocation and continuation. Exact manifest/revision and real tests are release gates. Existing declarations cannot prove sandbox safety. |
| Web/cloud | Tenant-authenticated gallery/editor/runtime, signed upload/read flow, rate/quota policies, online revocation, cache and share access controls. |
| Mobile | View/share/revoke/approve/export and supported authoring interactions with capability-filtered UX, bounded downloads, offline cache policy, correct account/session and deletion receipts. Actual mobile counterpart must pass workflows. |

## Full inspection and extraction plan

Child [inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/connected-services-artifacts.md:172) records relevant large files and seams. Domain06 directly affects base side_panel 576 lines, file_history 1333, applet view 512, protocol lib 1077/wire1087/events1207, server client_lifecycle3865/client_state1441/client_actions1195/lightweight_control1186, TUI server_events3499/state_ui2182/ui_pinned1236, and cloud_move2650. Inspect each entire affected file before change. Extract panel repository versus hydration/budget/snapshot, applet nodes versus actions, history projections versus transport, lifecycle subscription/fanout versus typed handlers, and renderer layout versus content. Shared-file ownership starts at M0. Domain06/07 owners coordinate extractions before domain handoff; phase09 reconciles completed contracts and phase10 controls final shared-client cutover.

The report's remaining service/browser/account large-file inventory is part of transitive closure, assigned primarily07/08/03/04. Each newly discovered affected dependency over500 also requires full inspection and recorded extraction decision. Counts are planning observations, remeasure after changes. Focused panel139/applet424/base applets381/validator345/client_writer129 remain reusable, and need no mechanical split.

## Migration, retention, rollback and support

Import existing panel IDs and applet instances with stable provenance and a local-only ownership class until authenticated owner adoption. Preserve original managed files and linked originals. Materialize linked assets into an explicit transfer bundle only with access/consent and digest receipts. Never upload linked filesystem content merely because a panel references it. Migration inventories instances, files, schema, digests, failures and excluded grants; supports dry-run, backup and resumable import. Preserve legacy display projection until client minimum-version acceptance.

Define draft/version/blob/cache/tombstone/backup retention, user recovery window, legal hold and hard-delete meaning in the service contract. Soft delete revokes shares/runtime immediately, then records every copy and eventual purge result. Garbage collection checks live references, uploads, migration/rollback pins and KEEP evidence. Account deletion coordinates07 and cannot be called complete when backend deletion is pending. Exports include manifest/version/assets/provenance with grant secrets excluded. Data residency/encryption and backup access policies are deployed controls.

Rollback restores schema readers, object pointers, client compatibility and service routes without re-enabling revoked grants or deleted shares. New writes are blocked during incompatible downgrade, with preserved drafts and actionable recovery. Test restore from backup and tombstone replay before launch. Support diagnostics expose IDs/revisions/errors and require preview before content upload. Runbooks cover stale edits, orphan uploads, viewer crashes, revoked links, corrupt blobs, quota, deletion backlog and uncertain publication.

## Qualification and release handoffs

Proposed release targets are zero cross-tenant reads/effects, zero stale overwrite, zero grant replay, zero acknowledged-version loss under crash injection, and enforced payload/resource limits under10,000 versions/tenant with100 concurrent editors in the declared reference deployment. Proposed revocation deadline is at most5 seconds for authenticated runtime/reads; any bearer-link grace is separately disclosed and tested. Establish measured gallery/read/write latency SLOs and storage/egress budgets during phase11, with alerting for pointer/blob mismatch, conflict rate, outbox lag, orphan growth, sandbox denials, runtime resource exhaustion and deletion backlog. These are requirements, not existing guarantees.

Run actual create → preview → private publish → gallery on a new session → stale concurrent edit → second-account share → revoke while open → denied read/runtime → export → soft delete → recover → hard-delete receipt. Exercise real Desktop and mobile, forged messages, undeclared capabilities, account switch, expired grants, old clients, failed upload, network outage, source-host shutdown, archive move/return/group, interrupted commit, backup restore and malformed active content. Existing panel/applet/type/legacy-client tests are reusable but were not executed for this plan. Sandboxed real service contracts and renderer attack tests are mandatory, not unit-only substitutes. Obtain actual isolated identities through supported login, never fabricate accounts or credentials.

Authoritative sources read2026-11-30 include [S3 conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html), [presigned URL lifetime](https://docs.aws.amazon.com/AmazonS3/latest/userguide/using-presigned-url.html), [object ownership](https://docs.aws.amazon.com/AmazonS3/latest/userguide/about-object-ownership.html), and [R2 Workers API](https://developers.cloudflare.com/r2/api/workers/workers-api-reference/). They establish adapter constraints, not deployed Jcode guarantees. Source-specific409/412/null conflict and multipart recovery behavior must be preserved in conformance tests.

Root09 accepts A06-01 schemas, storage/runtime decision, service owner, command dispositions and lock map. Phase10 requires A06-02 through07 plus actual companion adoption/migration. Phase11 requires A06-08 with complete workflow, threat, load, retention and service evidence. Phase12 requires deployed private storage/runtime policies, rollback/restore rehearsal, support ownership and release acceptance. Unverified Desktop/backend internals become explicit implementation and qualification tasks, never a permanent disclaimer excusing release work.
