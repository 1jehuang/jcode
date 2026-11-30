# Phase 12: production rollout and operations

Execution mode: serial barrier
Depends on: phase 11 immutable acceptance bundle
Produces: deployed, recoverable and supported full product with verified runtime identity

This is the final execution phase, not a placeholder for unfinished functionality. It begins only when all required domain features, companion clients, services, migrations, documentation, modularity requirements and acceptance evidence are complete. A missing essential item returns to its owning phase and invalidates the affected release evidence.

## Release package and ownership

One release coordinator owns version/tag/channel selection, artifact promotion, service migration order and incident decisions. Domain parent agents own their runbooks and failure diagnosis. Child investigators may collect bounded evidence, but cannot independently deploy a shared service, rotate a grant, alter a schema or promote a client channel.

The release package contains exact source/build hashes, signed binaries and service images, SBOM/dependency/license information, protocol/schema compatibility ranges, generated command reference, migration journal/restore tool, tested backup, support diagnostics schema, platform capability matrix, module/header graph report, performance/security/acceptance results and rollback procedures. Secrets and tenant/user records remain outside the package.

No release step is authorized by this planning document alone. During execution, use the authorization already granted for the concrete deployment and external effects. Preparation, qualification and reviewable artifacts are completed before any permission required for a final irreversible action is requested.

## Deployment and promotion order

1. Verify the immutable release bundle against phase 11. Build reproducibly from the approved commit, validate signatures and outgoing secret scans, and prove that the package corresponds to the tested contract/schema. A rebuild with a new hash requires equivalence evidence or targeted requalification.
2. Provision or verify owned service infrastructure, isolated origins, object storage, metadata store, durable job workers, queues, identity/secrets, audit retention, backups and network rules. Use declarative configuration with validated rollback. Hosted artifacts, account/continuation services and durable workers must exist before clients advertise them.
3. Deploy backward-compatible service readers and authorization checks. Migrate storage with recorded checkpoints and backups. Keep the previous supported client/server able to read its documented state until the compatibility window closes. Unsafe downgrade paths fail explicitly.
4. Deploy authoritative daemon/runtime services with effect journal, policy/sandbox enforcement, lease fencing and active revocation enabled. Reconcile existing live runs and uncertain external effects before accepting new work on the migrated ownership epoch.
5. Deploy actual Desktop, gateway/web and mobile counterpart implementations in their coordinated repositories/services. Verify continuation handshake, artifact/session transfer, principals, revoked grants and acknowledgements. Version-gate discovery until the counterpart is healthy.
6. Promote CLI/TUI/ACP/SDK clients through internal, limited and general availability cohorts with the same complete feature set. Cohorts reduce blast radius, not product scope. Controls are reversible operational deployment gates. They do not leave required functionality for a later product phase.
7. Exercise representative real workflows after each promotion. Record the binary serving each request, protocol/schema, service instance and state/effect receipts. Verify current launcher/channel and long-lived daemon symlinks where used. A freshly built executable does not prove the active daemon was replaced.
8. Promote to general availability only after the cohort observation budget and all stop conditions pass. Publish complete migration guidance, command differences, supported environments, capability explanations and operational support documentation.

## Runtime verification

Use dedicated task/test storage and accounts for smoke workflows. Confirm installed client version, resolved daemon image, socket/service identity, selected provider/account, extension snapshot and schema generation before testing. Test new conversation/resume, provider change, enforced plan denial, skill/MCP invocation, durable schedule across restart, detached worker reattach, artifact private publish/share/revoke/delete, remote/Desktop/mobile continuation and recovery from a failed operation.

Verify that no synthetic prompts appear in user history and that no fixture shares a credential or artifact with production users. Inspect the actual persistent result, remote receipt and companion acknowledgement. A successful HTTP status, menu entry or launcher process is insufficient on its own.

## Observability and service objectives

Deploy dashboards and alerts before increasing traffic. Track command acceptance/completion/rejection by canonical ID and client, p50/p95/p99 latency, busy/cancel outcomes, stale revisions, reconnect recovery, unknown external effects, policy/sandbox denials, grant revocation lag, extension refresh failures, lost/misfired schedules, worker leases, PR-head drift, artifact ACL/content conflicts, transfer failures, migration errors and diagnostic redaction failures.

Use bounded cardinality. Keep identity correlation in access-controlled receipts, not raw credentials or prompts in metrics. Sampling cannot hide integrity events. Auditable effect/state transitions and mandatory revocations use durable records with declared retention and deletion behavior.

Adopt the measured budgets from [phase 11](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/11-production-qualification.md). Define alert thresholds, burn-rate windows, incident severity and owner before rollout. The hosted API target is at least 99.9% monthly availability for owned control-plane services, with dependency-specific status and degraded behavior. Product documentation reports actual supported capacities and failure domains.

Required runbooks cover:

- Lost acknowledgement and uncertain external effect reconciliation, including safe retry and operations that cannot be automatically reversed.
- Missed/duplicate jobs, worker lease/fencing failures, stuck cancellation, process-tree cleanup and worktree reclamation with ownership proof.
- Session/context corruption, failed migration, backup restore, incompatible newer schema and provider conversation recovery.
- Artifact ACL leak, compromised share/continuation grant, active gateway/WebSocket revocation, malicious content and cross-tenant isolation incident.
- OAuth/account revocation, credential-store failure, unsupported provider operation, duplicate reset/payment redemption and vendor outage.
- Extension/plugin supply-chain incident, invalid signature, unsafe imported configuration, hook failure and emergency policy enforcement.
- Service/daemon/client version skew, update failure, signature mismatch, launcher/daemon identity mismatch and rollback.
- Privacy/export/deletion requests, consent receipt retrieval, support bundle review and retention enforcement.

Each runbook identifies commands/tooling, expected outputs, authority, effect boundaries, evidence retention and escalation. Test them with operators who did not write the implementation.

## Stop conditions and rollback

Immediately stop promotion for data loss, cross-tenant access, bypassed policy/sandbox, unbounded retries/resources, duplicate paid/external effects, missed accepted jobs, unexplained state divergence, active revoked access, broken migration/restore or an essential client unavailable after its advertised activation. Drain or fence work before changing authority. Preserve effect journals and immutable evidence.

Rollback follows the tested compatibility matrix. Repointing a binary or redeploying an old image alone is insufficient if schema, grants, live leases or external effects changed. Restore a compatible reader, reconcile jobs/effects, revoke compromised grants and retain ownership epochs. Do not erase user/session data or replay effectful commands to manufacture a green status. If reversal is unsafe, hold the supported containment state and execute the tested forward-repair procedure.

The general-availability decision requires the named coordinator to confirm all stop conditions are absent and all evidence matches the promoted versions. Security and data-integrity failures cannot be waived by calling them a later improvement.

## Documentation and operator readiness

Ship generated command/help reference, compatibility migration guide, platform/provider support matrix, scope/persistence descriptions, examples for common user workflows, extension authoring schema, sandbox/permission explanation, account/privacy controls, backup/restore instructions and troubleshooting. Give users a safe way to inspect current mode, capability, version, host and pending operations.

Every delivered first-party source file complies with the top purpose comment, outbound module/file tree and reusable inbound consuming tree requirements of [phase 00](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/00-code-modularity-and-engineering-standards.md). Every file over 500 physical lines has its current cohesive-extraction decision verified at the promoted commit. Regenerate module trees, inbound consumers, command coverage and large-file decisions from the promoted commit. Check that code extraction improved reuse rather than leaving duplicate legacy implementations. Companions and service repositories supply equivalent reports.

## Final completion gate

The full product is generally available on its declared supported clients and platforms. All required features are implemented, migrations and rollback are proven, services have ownership/on-call/runbooks, acceptance evidence matches production images and command documentation matches discovery/dispatch. There are no essential deferred features, undocumented compatibility choices, unknown factual premises, unresolved security/data-integrity defects or missing modularity/header work.

Stop only task-owned processes and remove exact disposable build/test resources, temporary accounts/buckets/repositories, downloads and per-task caches after retaining required sanitized evidence. Preserve user/session data, active builds, rollback versions, credentials and uncommitted work. Give retained evidence a clear owner, purpose and retention date. Record final deployed versions, validation result, known externally unavailable vendor operations and cleanup receipts in the release report.
