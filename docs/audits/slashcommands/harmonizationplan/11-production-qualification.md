# Phase 11: production qualification

Execution mode: serial barrier
Depends on: phase 10 integrated clients and migrated state
Produces: reproducible full-product acceptance evidence and a release decision with no essential open defects

Qualification exercises the finished stack through its real interfaces. It does not substitute parser unit tests, mocks, screenshots or a successful build for working command behavior. Specialist agents may execute disjoint suites in parallel, but the release candidate, fixtures and evidence ledger have one coordinator and one immutable identity. A new code change invalidates the affected results and any integration result that depends on it.

## Required evidence ledger

Create a versioned acceptance ledger linking each audited command report and preserved Jcode capability to requirements, implementation modules, client/platform/provider contexts, test cases, evidence artifacts and observed results. Include negative capability cases deliberately. Every entry states whether it is a static check, synthetic harness, representative integration or completed user workflow. Only the evidence appropriate to the requirement closes that requirement.

Identify source commit, build hash, daemon binary, service version, protocol/schema version, fixture seed, environment, account capabilities, resource limits and test time. Retain sanitized logs, effect receipts and state digests. Never retain live secrets or user-session transcripts as synthetic fixtures. Use task-owned `JCODE_HOME`, `JCODE_TEST_SESSION=1`, sockets, ports, storage buckets, repositories and accounts. Keep benchmark and test sessions out of normal history.

The current plan's child reports in [research](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research) distinguish inspected source/tests from unobserved runtime behavior. Execution must close their relevant unknowns with evidence. A proposed acceptance scenario is not a passed test.

## Acceptance suites

| Suite | Required real checks | Failure injection and adverse paths |
| --- | --- | --- |
| Command kernel | Shared names/aliases/grammar, help and completion, literal escape, paths/quotes/Unicode, dynamic refresh, unsupported results | Collision, stale descriptor, malformed arguments, hidden/internal/model-only invocation, hostile extension names |
| Sessions and context | Clear/resume/branch/fork/rename, copy/export, context budget, focused/automatic compaction, rewind and file restoration | Lost acknowledgement, stale revision, concurrent clients, corrupted or full disk, partial export, interrupted summary, provider conversation mismatch |
| Providers and accounts | Discovery/forced refresh/last-good catalog, model/effort/fast changes, auth/logout, usage/reset preview and confirmation | Account/session switch during async result, failed refresh, malformed schema, revoked login, unsupported effort, duplicate redemption and uncertain remote outcome |
| Policy and sandbox | Read/ask/deny precedence, plan transitions, actual filesystem/process/network containment, attenuated worker/MCP/skill grants | Shell composition, path/symlink/rename races, arbitrary MCP effects, stale approval, hook bypass, inherited descriptors, child processes, platform capability mismatch |
| Extensions and imports | Skills and chains, argument substitution, hooks, plugin components, MCP prompt/resource/tool contributions, settings/agent imports | Malformed frontmatter, unsupported fields, untrusted directory, revoked source, partial reload, duplicate names, executable expansion before admission, provider removal reactivation |
| Durable workflows | Background/detach/reattach/subtask/batch, schedule/loop/goal, run/verify, worktree ownership, PR review/watch | Crash between dequeue and delivery, lease expiry/fencing, host reboot, duplicate job, missed intervals/DST, cancel/effect race, webhook duplication, changed PR head, failed push, stale grant |
| Artifacts and design | Create/edit/version/render/export/publish/share/revoke/delete, runtime capability requests, templates, live collaboration | Cross-tenant ACL, stale content/ACL revision, malicious HTML/content, large upload, expired grant, concurrent update, archive omission, deletion retention/backup restoration |
| Connected apps and clients | TUI/SSH/ACP/CLI/SDK, browser/IDE, gateway/Desktop/mobile/cloud continuity | Disconnect/reconnect, expired ticket, replay, wrong principal/host, active revocation, absent acknowledgement, version skew, failed transfer and partial target activation |
| Presentation and accessibility | Narrow Unicode chrome, input/drafts/images, terminal setup, editing modes, theme/output/usage display, text-only/headless/keyboard/screen reader | Tiny widths, missing clipboard/editor, unsupported terminal, rapid resize, bidi/control text in names, delayed streaming, modal/queued command interaction |
| Operations and supply chain | Install/update/restart/reload, signed artifacts, service startup/shutdown, backup/restore, diagnostics and support bundles | Invalid signature, interrupted install, incompatible reader, service outage, no credential, redaction failure, resource exhaustion, rollback during active work |

Cloud and companion-client functionality is accepted in its actual supported product environment. A local simulation can test failure handling but cannot close actual Desktop acknowledgement, hosted ACL, mobile continuation, provider redemption or deployment requirements. Missing controlled accounts, service endpoints or platform access is an acceptance blocker with a named owner. It cannot be relabeled as a pass or permanent deferral.

## Performance, capacity and reliability targets

The following numbers are proposed release requirements, not measurements of current Jcode. Phase 00 records a reproducible baseline and each owner confirms workload realism. Phase 09 may tighten them or document a justified product-specific budget before implementation freeze. Relaxing a requirement after a failed run requires an explicit recorded decision and a new run.

- Local parsing, descriptor lookup and cached completion at 10,000 contributed commands: p95 at most 10 ms and p99 at most 25 ms on the lowest supported test machine. Record CPU, allocation and memory use under Unicode and duplicate-name workloads.
- Cached informational command acknowledgement on a local socket: p95 at most 100 ms. Remote acceptance/progress acknowledgement: p95 at most 500 ms after excluding measured network transit. Long operations return an accepted/progress state within one second and remain cancelable.
- Scheduler correctness at the declared capacity: zero lost accepted jobs and zero untracked duplicate external effects through crash/restart/partition scenarios. Run a 24-hour soak with at least 1,000 durable runs, 100 concurrent sessions, 20 connected clients and explicit quota/backpressure limits. If supported product capacity is higher, test that capacity and headroom as well.
- Recovery on the supported fixture workload: restore accepted local durable work within 60 seconds after daemon restart; no loss of acknowledged session/artifact metadata. A provider outage may delay execution but must not lose or silently reauthorize work.
- Hosted control plane: monthly availability objective at least 99.9% for owned APIs, with dependency outages separately reported and useful degraded responses. Replicated acknowledged metadata targets zero recovery-point loss within the designed failure domain. Demonstrate backup restore and a service recovery objective of 30 minutes or less on the release dataset.
- Cancellation admission: acknowledge a stop request within one second under expected load, then report actual quiescence or a reconciled noncancelable effect. Acknowledgement is never mistaken for completed process termination.

Measure memory growth, task/event/log retention, file descriptors, process count, socket connections, storage I/O, network retry volume and per-account cost. Put finite bounds on queues, concurrent jobs, uploads, artifact versions and retries. A retry storm, leaked process tree or indefinite pending request fails qualification even if happy-path latency meets its budget.

## Security and privacy qualification

Verify principal, session, tenant, host and grant binding at every effect boundary. Test invalid audience, expiry, revocation, replay, cross-tenant references, confused-deputy paths and stale ACL/policy epochs. Confirm secrets remain in credential stores and travel only through the intended secret-reference resolution path.

Exercise malicious extension files, prompt content, hook outputs, artifact HTML, shell arguments, exported transcripts, terminal control strings and imported configuration. These are data, not authority. Test diagnostic bundles for credential fields, account identity, transcript consent and safe defaults. Known removed/internal commands must not bypass admission through direct protocol invocation.

Run supported OS and architecture matrices with the actual sandbox backend and declared filesystem/network rules. If a platform cannot provide the claimed containment, the UI and server capability must reflect that fact and enforce the chosen product fallback. Essential containment requirements cannot be satisfied by asking the model not to write.

## Modularity and repository quality gates

The [phase 00](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/00-code-modularity-and-engineering-standards.md) inventory must cover every first-party code file, including tests, tooling and companion/service work delivered by this program. Zero missing purpose headers, stale outbound/inbound trees, dependency cycles, orphan owned modules, unreviewed files over 500 physical lines or unjustified duplicate service implementations are allowed.

For any retained file over 500 lines, require the recorded cohesive-extraction assessment and a reviewed reason it cannot be improved without losing cohesion. Repetitive fixtures and generated files use generator/source metadata with an explicit checked policy. Exceptions expire or are invalidated on structural change. Blanket legacy exemptions fail the gate.

Run formatting, type/build/lint checks, dependency and license checks, secret scans and appropriate security tests. Compare semantic behavior across extraction. Do not create tests that merely mirror one implementation branch or inflate coverage. Use independent state invariants, protocol contracts, persistence recovery and representative user workflows.

## Evidence review and failure closure

Partition execution by independent domain/platform to use subagents. Every suite has an execution parent that requests narrowly scoped investigations from child agents when a failure needs tracing. Child reports return to that parent for synthesis. Root receives decisions and evidence summaries, not unbounded logs. The coordinator owns release-candidate identity and cross-suite interactions.

A failing suite produces a reproducible case, expected and observed state/effect, responsible module owner and impact set. Fix the root cause, then rerun the failed case and affected integration paths. Do not repeatedly rerun green suites without a new reason. Security, durability, data loss, essential accessibility, unresolved external effect and mandatory-feature defects block release. Cosmetic classifications require concrete impact evidence rather than a broad waiver.

## Exit gate

All requirements in the complete command ledger, client matrix, modularity inventory and production-operation contract have appropriate passing evidence. No essential feature, required platform integration, security finding, migration defect, recovery gap or unresolved factual assumption remains. External dependencies with no supported operation have the complete truthful capability behavior agreed in phase 09 and tested in every client.

Deliver the immutable acceptance bundle, artifact hashes, defect closure register, measured budgets, redaction review, migration/backup receipts and supported-version matrix to [phase 12](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/12-production-rollout-and-operations.md). Qualification does not authorize sending real messages, purchases or public publication outside the controlled acceptance scope.
