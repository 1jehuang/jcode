# Full-product slash-command harmonization plan

This plan takes the audited command set through complete production delivery. It is a plan, not a statement that the proposed features are implemented or qualified. Planning baseline is `27477f0df78190e50b3f2d737e7c6fec90495321`, verified by child researchers to contain the same product source as the prior audit baseline. All 149 individual audit reports have exactly one primary implementation owner in [command ownership](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/command-ownership.json). Preserved Jcode-only capabilities are mandatory scope as well. The same manifest assigns all 141 captured Jcode registrations a native preservation owner, including hidden and remote-only names. Existing meanings and imported meanings share reviewed descriptors without duplicating effect authority.

The files are ordered with parallel preparation and domain work first. Serial integration and production gates are at the bottom. A top-listed phase is not automatically independent for every implementation task: its provisional contracts, module investigation and fixtures can start immediately, while effectful implementation waits on the exact milestones in the [acyclic dependency graph](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/milestone-graph.json). One owner controls shared-file integration.

## Parallel preparation and domain delivery

| Phase | Deliverable | Ownership and handoff |
| --- | --- | --- |
| [00. Code modularity and engineering standards](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/00-code-modularity-and-engineering-standards.md) | Repository-wide code ownership, module headers/trees, >500-line extraction decisions and CI checks | Horizontal tool owner and residual crate cohorts. Domains own their actual extracted files |
| [01. Command kernel and contracts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/01-command-kernel-and-contracts.md) | Shared grammar, descriptors, capability/discovery, typed invocation/results and compatibility fixtures | Pure neutral kernel. No TUI or provider execution dependency |
| [02. Session and transcript services](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/02-session-and-transcript-services.md) | Transactional lifecycle, cloning, context/compaction/checkpoints and readable export/copy | Session/state owner, immutable revisions and receipts |
| [03. Policy, trust and sandbox](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/03-policy-trust-and-sandbox.md) | Enforced planning, approval/rule semantics, directory trust, attenuated grants and real containment | Effect admission and actual executor enforcement |
| [04. Extension and guidance runtime](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/04-extension-and-guidance-runtime.md) | Skills/plugins/hooks/MCP prompts and server skills, atomic refresh, imports and authoring | Immutable contributions and prepared invocations, policy remains authoritative |
| [05. Durable agents, scheduling and PR workflows](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/05-durable-agents-scheduling-and-pr-workflows.md) | Recoverable work, recurrence, workers/workspaces, recipes and exact-head external effects | Durable run/effect owner, reuse existing execution and worktree helpers |
| [06. Artifacts, design and publishing](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/06-artifacts-design-and-publishing.md) | Complete artifact storage/versioning/ACL/runtime/authoring/export/publication lifecycle | Content and access owner with explicit service and client work |
| [07. Connected apps, cloud and account services](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/07-connected-apps-cloud-and-account-services.md) | Cloud/mobile/Desktop/browser/IDE continuity, revocation, hosted accounts and capability adapters | Connection/continuation authority and companion acknowledgements |
| [08. Client experience and provider controls](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/08-client-experience-and-provider-controls.md) | Provider/model/auth/settings, presentation/accessibility, usage/diagnostics and lifecycle experience | Domain view/control services, every async result bound to identity/revision |

Independent module preparation is parallel. Runtime implementation consumes upstream ports and qualified capabilities. Domain integration is allowed before the final freeze so real effects, persistence and cancellation can be qualified. Shared adapters do not receive competing unsynchronized patches. The final authoritative client switch belongs to phase 10.

## Serial convergence and production completion

| Phase | Entry | Completion |
| --- | --- | --- |
| [09. Contract convergence and compatibility decisions](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/09-contract-convergence-and-compatibility-decisions.md) | Complete domain handoffs and modularity remediation | One versioned schema/name/disposition/effect-owner bundle with migration and rollback contracts |
| [10. Client adoption and transactional migration](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/10-client-adoption-and-transactional-migration.md) | Frozen contract bundle | Actual local/connected/SSH/ACP/CLI/SDK/companion routes adopted, durable data migrated and rollback proven |
| [11. Production qualification](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/11-production-qualification.md) | Integrated immutable release candidate | Real user workflows, fault/security/load/accessibility/recovery suites pass with complete requirement traceability |
| [12. Production rollout and operations](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/12-production-rollout-and-operations.md) | Accepted release bundle | Complete product deployed, runtime identity verified, monitoring/on-call/runbooks and rollback working |

```mermaid
flowchart TD
  P[Parallel preparation in 00 through 08] --> K[Shared provisional contracts and engineering checks]
  K --> D[Dependency-aware domain implementation and qualification]
  D --> F[09 Contract convergence]
  F --> I[10 All-client adoption and migration]
  I --> G[Integrated module and header graph]
  G --> Q[11 Full production qualification]
  Q --> R[12 Deployment and operational acceptance]
```

The compact diagram does not replace the [40-milestone graph](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/milestone-graph.json). Domain detail IDs map to its summary milestones. No serial barrier is an upstream prerequisite of the domain completion it waits on.

The canonical graph separates provisional contracts from compiled implementations. `WD/WR` supply durable effects and workers before hosted scheduling, `AL` supplies the artifact manifest before cloud movement, and `CA/CP` supply actual hosted identity and placement. `AH` supplies artifact retention before connected privacy orchestration, while `C2` supplies account deletion/continuation before final artifact integration. Guidance prepares under `E2`, then directory state commits under `PD`. Handler receipts under `H1` precede `K3`; domain qualification consumes `K3`. These splits keep shared ownership and real upstream work explicit.

## Binding engineering requirements

Every first-party code file requires a top comment explaining functionality and a direct outbound module/file tree. Extracted and reusable modules also require the inbound consuming-file tree. Trees include actual internal paths, external package grouping, conditional/dynamic edges and a reviewed source-of-truth manifest. Generated code receives the header from its generator. Vendor provenance is classified explicitly, with maintained forks/patches owned rather than hidden by an exclusion.

Every code file above 500 physical lines receives a responsibility/caller/state/dependency review and a concrete reusable-extraction decision. Prefer cohesive modules at most 500 lines. Keep a single owner for policy, persistence and external effects. A size exemption needs a reviewed cohesion reason, exact boundary and re-review trigger. There is no legacy blanket exemption, arbitrary line splitting or giant replacement utility file.

The retained lexical inventory contains 3,040 code candidates and 829 above 500 lines. It includes test/vendor/generated candidates and does not semantically classify all of them. Phase 00 requires complete first-party classification and closure, while the child reports supply detailed domain extraction seams. The checker requirements cover all first-party code, tests and tooling, plus companion/service repositories delivered by this program.

No required feature, security boundary, error path, migration, accessibility requirement, test, service deployment or operational readiness work is left for a later product phase. Required artifact hosting, durable execution and integrations are actual work packages. Vendor-exclusive account APIs are handled through explicit qualified capabilities and truthful unavailable states where no supported API exists. That product boundary cannot be used to omit provider-neutral functionality.

## Research and delegation model

Three parent agents owned the domain plans. Five child investigators traced source and authoritative online contracts, reported directly to their assigned parents, and retained bounded evidence. The root coordinated interfaces, ownership and serial gates. The runtime only lets the root create workers, so the root created the child investigators on their parents' behalf. Parents synthesized their reports rather than filling the root context with first-pass research.

Use the same pattern during implementation: one parent owns a coherent workstream and state, child investigators answer narrow questions and return call paths/evidence/unknowns, the parent makes the design decision and reports the concise result upward. Shared schema, manifests and authority changes have exactly one integrator. Do not spawn unbounded reviewers or duplicate agents on the same files. Independent implementation lanes follow the ownership and milestone manifests.

Retained research:

| Evidence | Coverage |
| --- | --- |
| [Command kernel](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/command-kernel.md) | Real input/parse/dispatch/protocol/server/result paths, dependencies, ACP references and code inventory |
| [Lifecycle kernel](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/lifecycle-kernel.md) | Restart/reload/update/quit, install/channel identity and rollback paths |
| [Remaining source closure](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/source-closure.md) | ACP cancellation/cleanup, daemon cancel timeout, SDK SSH and handwritten TypeScript contracts |
| [Session/provider services](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/session-provider-services.md) | Lifecycle, storage, context, model/config/auth and presentation/control paths |
| [Policy/extension runtime](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/policy-extension-runtime.md) | Actual effect boundaries, provider/worker bypasses, hook/MCP security and current server-skill extension contract |
| [Durable workflows](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/durable-workflows.md) | Actual restart and delivery guarantees, queue gaps, worktrees and GitHub/queue references |
| [Connected services/artifacts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/connected-services-artifacts.md) | Panels/applets/cloud/gateway/account call paths, external boundaries, artifact and continuation requirements |
| [Lexical code inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/code-file-inventory.json) | Declared language scope, physical counts and review flags for every captured code candidate |

The evidence distinguishes static source, source-read tests, online specifications and unobserved runtime behavior. Some traces refined the earlier bounded audit, including SSH route precedence, `/btw` conversation cloning, actual headless recovery, dequeue-before-delivery risk, native provider effects and the official MCP server-skill extension. The refined call paths govern these plans. External Desktop/backend behavior remains unverified until its named implementation and acceptance work is performed. Proposed module names, schemas and numeric objectives are design decisions, not existing guarantees.

## Coverage and reproducibility

[Command coverage](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/COMMAND-COVERAGE.md) maps all 149 audit reports and all 141 captured native registrations to their phases, with native visibility retained. Read the [Jcode reuse map](/Users/siavash/Projects/jcode/docs/audits/slashcommands/09-jcode-capabilities-to-reuse.md) alongside it so unique existing functionality is preserved. Each final implementation requirement needs an executable acceptance check and evidence matching its real risk.

Run from the repository root:

```sh
node docs/audits/slashcommands/harmonizationplan/validate-plan.mjs --write-coverage
node docs/audits/slashcommands/harmonizationplan/validate-plan.mjs
node docs/audits/slashcommands/evidence/validate-audit.mjs
python3 docs/audits/slashcommands/harmonizationplan/research/collect-code-inventory.py
```

The [plan validator](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/validate-plan.mjs) checks the 13 phase files, exhaustive single ownership of 149 reports and 141 native registrations, an explicit command spelling in each report's owning phase, acyclic milestones, pre-cutover ordering, required plan elements and local links. It does not certify semantic completeness or production runtime. The [inventory collector](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/collect-code-inventory.py) reproduces the declared lexical language boundary without executing project code. Newly tracked planning tools or source changes alter current counts; the retained baseline remains immutable evidence.

Planning is complete when these documents, ownership and dependencies agree and every required product concern has concrete implementation and acceptance work. Production readiness is achieved only by executing all phase gates through 12. Writing this plan does not turn untested assumptions into facts.
