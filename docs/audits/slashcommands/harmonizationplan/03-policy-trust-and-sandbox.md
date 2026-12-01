# 03. Policy, trust and sandbox

Status: proposed domain contract with delegated baseline source evidence, pending phase 09 convergence and runtime qualification. Planning baseline is `27477f0df7`. Prior audit citations below describe their recorded checkout and are not silently reclassified as baseline verification. This document specifies implementation work, not implemented or tested behavior.

## Scope and command ownership

This parallel track owns `/plan`, `/permissions`, `/allowed-tools`, `/sandbox`, `/add-dir`, `/cd`, `/hooks`, `/auto-mode-setup`, `/fewer-permission-prompts`, and policy explanation and migration for `/claude-approvals`. It owns the enforcement contracts used by every tool, worker, skill, hook, MCP invocation, scheduled job and remote client. Track 04 owns hook discovery and extension publication. This track owns hook authorization and blocking semantics. Track 02 owns session storage and working-directory persistence. This track owns validation of directory transitions and trust changes.

`/plan` becomes an actual execution mode. Existing plan cards and todo conversion remain reusable presentation. `/permissions` edits Jcode rules, with an alias for `/allowed-tools`. Imported syntax receives an explicit compatibility result. `/sandbox` reports the actual host boundary and manages its configuration. `/add-dir` grants filesystem access without implicitly discovering configuration. `/cd` changes session directory through a transaction. `/hooks` shows effective registered hooks and their real security effects. Policy-authoring workflows produce validated proposals before applying changes.

There is no generic equivalent of a vendor's classifier account. `/claude-approvals` may explain or import supported policy fields, but invoking an unavailable vendor engine returns `unavailable_vendor_service` with the provider, required capability, evidence provenance and supported Jcode alternative. An installed-but-disabled declaration never becomes an enabled menu item. `/auto-mode-setup` configures only a separately qualified Jcode classifier capability. If that capability is absent, status and proposal validation work and classifier activation returns `unavailable_backend`. Phase 09 must decide the product's supported classifier backend and ownership before implementation freeze.

## Removed planning compatibility

`/ultraplan` has a retired compatibility descriptor with a precise explanation and a supported `/plan` destination. Do not reactivate retained vendor cloud code or queue a prompt through fallback. P03-01 supplies the descriptor, P03-02 enforces read-only planning, and P03-03 binds approval to an immutable plan version. Qualification submits the removed name through TUI, ACP and direct protocol, verifies no cloud launch or write, then proves local planning still works during cloud outage. Historical browser review is not a current vendor requirement. Saved reviewable plans and approval remain required Jcode functionality.

## Recorded behavior and evidence boundary

The prior command reports establish these bounded paths. Delegated investigators must reconcile them against the planning baseline and complete the enforcement path before freeze.

| Operation | Recorded call path and observed limit |
| --- | --- |
| Local planning | [commands_plan.rs:11](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_plan.rs:11) parses the command, `:27` builds a read-only synthetic prompt, and `:64` starts or interrupts a turn. The inspected handler does not install a tool permission mode. |
| Rule editing | [commands_dispatch.rs:273](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:273) and the registry examined by the audit did not provide a local rule editor. [permissions/lib.rs:18](/Users/siavash/Projects/jcode/crates/jcode-tui-permissions/src/lib.rs:18) reviews pending safety requests. This is adjacent approval infrastructure. |
| Hooks | [current run_pre_tool_gate](/Users/siavash/Projects/jcode/crates/jcode-base/src/hooks.rs:416) includes runtime pre-tool gates and post-tool feedback. [plugin_hooks.rs:26](/Users/siavash/Projects/jcode/crates/jcode-base/src/hooks/plugin_hooks.rs:26) adapts synchronous command hooks and reports unsupported events. This does not prove all handler types or events work. |
| Sandbox | [command-risk/lib.rs:29](/Users/siavash/Projects/jcode/crates/jcode-command-risk/src/lib.rs:29) describes defense in depth rather than OS containment. Registry absence establishes no slash route, not repository-wide absence of containment. |
| Directory transition | [commands.rs:2619](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:2619) reads the saved active directory. Prior audits found no `/cd` or `/add-dir` dispatcher route. |
| Client routing | [commands_dispatch.rs:15](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:15), `:106`, and `:273` distinguish terminal presentation, unsupported SSH operations and the fallback guard. [current ACP parser](/Users/siavash/Projects/jcode/src/cli/acp/builtins.rs:17) recognizes model/models/effort rather than these policy commands. |

Planning and vendor behavior inputs are the prior [workflow map](/Users/siavash/Projects/jcode/docs/audits/slashcommands/04-workflow-and-extensibility-map.md), [plan report](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/plan.md), [permissions report](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/permissions.md), [sandbox report](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/sandbox.md), and [hooks report](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/hooks.md). Official references are [permissions](https://code.claude.com/docs/en/permissions), [sandboxing](https://code.claude.com/docs/en/sandboxing), [hooks](https://code.claude.com/docs/en/hooks), and [approvals](https://code.claude.com/docs/en/approvals). They describe Claude contracts, not Jcode guarantees. No containment, model, approval or settings mutation was performed for this plan.

## Delegated baseline execution evidence

The retained [policy and extension evidence annex](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/policy-extension-runtime.md) records source inspection at `27477f0df78190e50b3f2d737e7c6fec90495321`, distinct from the invoking runtime `005fcbb160`. Its entry-to-effect, policy lifetime, native-provider and extraction tables are normative planning inputs. Existing source assertions were inspected, not run.

[tool/mod.rs:864](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/mod.rs:864) enters Registry execution, [session policy:912](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/mod.rs:912) checks session policy, [transform:949](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/mod.rs:949) applies input transformation, [gates:963](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/mod.rs:963) runs gates and [remote:998](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/mod.rs:998) or [local:1000](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/mod.rs:1000) dispatches effects. The snapshot can become stale across awaited hooks. Therefore P03-02 requires normalization and revision recheck after rewrites immediately before dispatch. [bash.rs:871](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/bash.rs:871) invokes the risk gate, whose Confirm result accepts model-provided justification rather than authenticated human approval. [turn_execution.rs:1450](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/agent/turn_execution.rs:1450) validates tool lists, but no shared planning state was observed there.

The exact supplement also identifies [execute_internal:848](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/mod.rs:848), a crate-private Registry bypass whose production callers are internal MCP inspection and the user MCP management route. MCP retains tool-local checks, so do not describe this as an unrestricted model API. Replace the bypass with a typed user-management/inspection authority. Batch and codemode re-enter Registry. NativeToolCall uses tool_handoff into Registry, while standard tool events have a separate earlier validation path. Test each path explicitly.

The annex follows write/edit/patch through path resolution, parent creation, file locks and tracked history. Those correctness mechanisms do not enforce root grants. Denial must precede parent creation, history backup and mutations, including restore paths. The remote worker's `execute_local` bypasses runtime hooks/session policy, so worker frames must carry authenticated effect identity, revision and restrictions, with a final worker guard. Cancellation without effect-owner acknowledgement reports unknown outcome.

Native provider effects are a separate enforcement owner. The annex traces Claude runtime control/settings/file routing: omitted mode defaults to bypassPermissions in inspected settings tests, instance arguments can override mode, and native Bash/read may execute outside Registry. Restrictive Jcode mode must either obtain a qualified provider enforcement capability or reject the unsupported route before starting. Hiding host tool schemas is insufficient. SDK enabled-list overlays currently replace prior allow/deny state in the inspected policy projection. P03-01 must replace accidental broadening with explicit authority precedence and test disconnect, stale owner drop and restart.

[hooks.rs:715](https://github.com/1jehuang/jcode/blob/27477f0df78190e50b3f2d737e7c6fec90495321/crates/jcode-base/src/hooks.rs#L715) is historical baseline evidence: it writes gate stdin before the timeout at baseline line 723. Current hook process ownership has moved to [process.rs](/Users/siavash/Projects/jcode/crates/jcode-base/src/hooks/process.rs:47), so this gap requires fresh qualification. At baseline, native errors could fail open. Hooks also launch host code outside Registry. Unify native/plugin runners with concurrent bounded stdin/stdout/stderr and one deadline spanning spawn through descendant cleanup. Mandatory policy hooks fail closed and any hook effects require admitted authority.

The annex's authoritative OS references require real backend qualification: Apple App Sandbox documentation does not establish a public arbitrary CLI Seatbelt API, Linux Landlock rights vary by kernel ABI, and Windows AppContainer needs actual token/capability/ACL setup. Pin mechanism and supported versions before freeze. Process cleanup or command-risk analysis cannot substitute for containment.

## Proposed reusable modules

Paths below are proposed, pending package dependency review in phase 09. Keep policy types independent of TUI, provider SDKs and transport connections.

```text
crates/jcode-policy/src/
  lib.rs                 public contracts and package dependency direction
  context.rs             tenant, principal, session, host and revision binding
  action.rs              normalized actions and declared effect classes
  rules/{schema,parse,evaluate,explain}.rs
  grants/{store,lease,inheritance}.rs
  trust/{identity,roots,transition}.rs
  planning/{state,approval}.rs
  decision/{request,receipt,broker}.rs
  hooks/{events,authorization,results}.rs
  proposal/{diff,validate,apply}.rs
crates/jcode-sandbox/src/
  lib.rs
  capability.rs
  profile.rs
  launch.rs
  process_tree.rs
  filesystem.rs
  network.rs
  backends/{macos,linux,windows}.rs
crates/jcode-app-core/src/policy/
  service.rs             authenticated application operations
  execution_guard.rs     final guard adjacent to dispatch
  directory_transition.rs
  persistence_adapter.rs
  event_publication.rs
```

`windows.rs` must report detected native capability truthfully. It cannot claim containment by forwarding to command-risk analysis. If a qualified Windows backend is unavailable, required-sandbox launches fail before spawn and the command offers an explicit supported execution host. Linux/WSL2 and macOS require independent OS probes. No host silently falls back from required containment to unrestricted execution.

The policy package evaluates facts. The sandbox package launches constrained processes. The execution guard owns the final admission check and cancellation linkage. Existing command-risk remains a reusable advisory classifier with a declared confidence and parser limits. Existing approval storage and permission UI should be adapted where their request lifecycle can satisfy the new contract, rather than duplicated.

### Concrete provisional interfaces

| Interface | Required fields and invariant | Consumers |
| --- | --- | --- |
| `PolicyContext` | tenant, principal, session, host identity, workspace identity, mode, policy revision, trust revision, extension revision, parent grant ceiling | Every admission route and child creation |
| `ActionIntent` | operation ID, tool identity/version, normalized resource targets, effect class, arguments digest, origin, requested environment and subprocess behavior | Executor, hooks, shell, MCP, inline skill shell |
| `PolicyDecision` | allow/ask/deny, reasons, matched rule provenance, effective constraints, expiry, revision tuple | Approval broker and executor |
| `AdmissionReceipt` | operation/action digest, principal/session/host, revision tuple, one-use nonce, expiry, sandbox profile digest | Final executor guard only, never prompt text |
| `PolicyProposal` | base revisions/hashes, exact file and rule diff, source window, rejected candidates, validation cases, credential exclusions | Policy setup and permission-tuning workflows |
| `DirectoryTransition` | old/new canonical identities, trust result, access roots, guidance and extension diffs, active-job disposition, expected session revision | Session service and track 04 loaders |
| `SandboxCapability` | host/OS/backend version, filesystem/network/process guarantees, dependency errors, unsupported effects, observed probe result | All clients and launch planner |

Receipts are opaque handles or authenticated local records. Clients cannot mint them. Bind remote requests to the authenticated tenant and session rather than accepting caller-supplied identity. Rule precedence is explicit: administrative mandatory denies and containment limits, session planning restrictions, user/project deny rules, narrowly scoped grants, ask rules, then the configured default. An allow never defeats a mandatory deny. Phase 09 must freeze exact precedence and migration behavior using collision fixtures before shared adapters and migrations integrate in phase 10. Isolated domain modules may implement provisional contracts during tracks 01..08.

A read-only declaration from an MCP server, plugin or model is untrusted metadata. Unknown effects require review or denial in plan mode. A shell string cannot be proven read-only by its name. Admit it only through a qualified restrictive profile or a defined inspection mechanism. Network access and external side effects remain separate permissions even when the local filesystem is read-only.

### Planning and grants

Persist `normal -> planning -> approval_pending -> executing` with an immutable plan version and content digest. Approval names that version, the proposed grant scope and the expected session revision. Editing a plan or changing policy invalidates pending approval. Entering planning takes effect before the next admission, including already queued model tool calls. Existing running work is explicitly classified and either cancelled, drained under its original receipt, or rejected by a documented transition policy. An old plan card cannot approve a newly generated plan.

Grant lifetime is one operation, one plan execution, one session or a named persistent scope. Every grant records actor, provenance, canonical target identity and revocation revision. Children inherit an attenuated grant ceiling. A worker, scheduled job, imported skill or hook cannot widen it. Detached jobs retain their principal and host identity, revalidate persisted grants on resume, and stop when required consent is no longer valid.

### Trust and directory changes

Separate trusted configuration roots, readable roots, writable roots and current directory. Canonicalize using filesystem identity and defend against symlink and mount replacement between approval and open. Resolve relative paths against the admitted working directory, never the client machine's directory. Added roots do not discover hooks, MCP, skills or instructions unless a separately reviewed trust transition authorizes those sources.

A `/cd` transaction stages target discovery without executing it, computes guidance/extension/policy changes, obtains any required trust decision, then atomically publishes the directory and revision tuple. Track 04 prepares the new snapshots. Track 02 persists the session transition. Running operations keep a bound directory handle or are cancelled before commit. A failed prepare leaves the original directory and snapshots active. Network filesystems and case-insensitive paths require explicit tested identity semantics.

### Hook and sandbox execution

Each event declares whether it can block, alter arguments or only observe. Parse command, HTTP, MCP, prompt and agent handlers as distinct types with versioned schemas. Unsupported handlers produce diagnostics before activation. Hook output cannot grant permission. Argument changes force normalization and re-evaluation. Pre-skill shell hooks run before inline expansion, not after a command has already executed.

Hooks have recursion limits, cancellation, output limits, timeouts, stable ordering and an explicit timeout/error policy per event. Security-critical pre-events fail closed. Observational post-events report failure without rewriting a completed tool result. Hook-launched actions re-enter admission with a nested origin and cannot bypass plan mode. Never invoke an executable hook merely to inspect configuration.

Publish a containment matrix for shell children, file tools, MCP processes and remote MCP services, hooks, helpers, browser/device actions and embedded runtimes. Each entry states OS boundary, policy-only control and external effects. Shell containment must cover descendants, file descriptor inheritance and proxy bypass attempts. Remote services cannot inherit local OS containment, so authorization must state the remote trust boundary. Unsandboxed retry is a new action with separate consent and cannot reuse a sandboxed receipt.

## Dependency milestones

`P03-01` publishes provisional policy/action/receipt schemas under summary milestone `P1`. Domain implementation consumes `K2` and these locally agreed ports. Phase 09 reconciles the completed domain contracts before client cutover, and is not an upstream dependency of this track. `P03-02` proves every executable route uses the final guard after all argument transformations. `P03-03` qualifies persisted attenuated grants, plan approval, expiry and active revocation. `P03-04` qualifies actual sandbox backends and containment reporting. `P03-05` qualifies trusted directory transitions with guidance/extension publication. Track 05 external effects require P03-02 and P03-03. Artifact runtimes also require P03-04. Remote continuation and relay operations require P03-03 with their track 07 identity contracts.

Long-lived relays, applet runtimes and streaming service sessions use revocable leases bound to current ACL/consent revisions, host, tenant and continuation epoch. Revocation closes active channels or cancels owned runtime work within a qualified deadline. Restart reconciles lease expiry, current policy and ACL before reconnecting. A continuation ticket is redeem-once and epoch-bound. It conveys a continuation identity, not authority to replay a tool admission receipt. Track 06 owns artifact consent and ACL revisions. Track 07 owns ticket redemption and relay teardown. The policy service supplies admission and revocation events.

Delegated baseline findings identify model-supplied shell risk justification and inert imported restrictions. The line-backed reconciliation above sets a design requirement: model-provided justification cannot substitute for human approval, and imported agent/skill tool lists must either attenuate executable grants or block activation with a diagnostic. The final guard must evaluate transformed arguments immediately before execution, including remote dispatch.

## Implementation sequence

1. Consume delegated baseline evidence. Inventory every admission, tool dispatch, subprocess spawn, approval persistence, hook invocation and policy mutation route. Close all unknown enforcement bypasses before freezing package contracts.
2. Add provider-neutral types and deterministic evaluators. Define a versioned rule grammar, exact path/argument matching, parse diagnostics, provenance and schema migration. Implement proposal dry-run and stale-hash rejection before UI mutation routes.
3. Extract approval lifecycle, trust identity and hook authorization components. Wire the final execution guard to all enumerated routes, including errors, retries, background work, skill expansion and MCP. Add coverage instrumentation that rejects any registered executable adapter without an admission category.
4. Implement planning state and one-use approvals through the session service. Preserve existing card rendering through an adapter. Implement grant attenuation and revocation notification to active jobs.
5. Implement qualified sandbox backends and probes, lifecycle ownership and required-boundary failure. Publish actual coverage. Add directory transitions with staged track 04 snapshot preparation.
6. Expose typed operations for status, rule edit/validate/apply, mode transitions, approval, sandbox configuration, root grants, directory transitions and hook inspection. Track 01 supplies parsing and availability descriptors. UI adapters contain no policy evaluator.
7. Add policy-authoring workflows with local fixture-backed simulation. Each proposed rule must explain its matches and nonmatches. History-derived prose never becomes a grant automatically.
8. Deliver the domain package and fixtures to phase 09. Phase 10 connects all clients and separate repositories. Phase 11 qualifies real backends. Phase 12 releases only after the gates below pass.

## Large-file review and ownership requirements

The delegated annex contains the baseline physical-line inventory and cohesive extraction decisions. Its full table is incorporated into this work package, including tool Registry, bash/edit/patch/MCP/remote/SDK, all turn loops, native provider settings/control/lifecycle, hooks, safety, file history, permissions UI and ACP. Each row's inbound/outbound responsibility is the required extraction boundary. The annex's completed transitive supplement adds shared server/session/config/native-provider/TUI adapters with exact counts and per-row decisions. Phase 09 must reconcile that observed closure against the generated graph and add a decision for every newly reached file above 500 lines.

Extract policy parsing/evaluation from safety orchestration, approval request persistence from UI polling, hook event decoding from process execution, directory preparation from session commit, and sandbox launch/profile construction from shell tool output handling. Retain cohesive files only with a reason and measured dependency graph. Never split by line count alone. The retained inventory is attached through the annex; full effect-adapter bodies identified as integration-review candidates must be reviewed before their implementation patch is accepted.

Every new or modified code file starts with a purpose comment and outbound module/file tree. Every extracted reusable file also documents the inbound consuming file tree. A generated ownership manifest records actual edges, purpose header hash and owner. CI compares header references to the generated graph, rejects stale or missing paths and accounts for conditional platform edges. Phase 00 supplies the shared generator convention through `M0/M1`; phase 09 checks final contract consistency. This requirement applies to adapters, tests and external client code as well as core packages.

## Client and external work packages

| Client | Required product route |
| --- | --- |
| Local in-process TUI | Typed local service adapter, mode/status display, pending request interaction and exact persistence scope |
| Connected TUI | Authenticated session service operations, revisioned updates, reconnect snapshot and stale-dialog rejection |
| Disconnected TUI | Read cached status with freshness label. Mutations require a local owner or reconnect, never silent laptop fallback |
| SSH TUI | Execute host-owned mutations on the session host. Terminal presentation stays on the viewer |
| CLI/headless | Structured status, proposal and validation output. Explicit operation IDs and noninteractive approval policy, no blocking dialog |
| ACP/editor/T3 | Capability advertisement plus typed policy operations and approval event mapping. Host slash conflicts are resolved in phase 09 |
| Desktop | Separate Jcode Desktop repository work package for policy panels, plan approval, directory trust, hook inspection and reconnect events against the same API |
| Remote gateway/mobile/web | Track 07 authenticates tenant/session scope and delivers approval events. Policy service rejects unauthorized approvers and replays |

Desktop and hosted authentication/event delivery are mandatory integration work packages with named repository owner, protocol version and acceptance fixture in phase 10. Missing repository access or service contracts block the full product gate, not the local feature's status label. No new hosted classifier or sharing service is assumed to exist.

## Failure, security and qualification matrix

Required tests include rule round-trip across restart, malformed and ambiguous patterns, shell composition/substitution, misleading MCP annotations, forged receipts, nonce replay, stale revision, wrong tenant/host/session, and admin deny versus hook allow. Plan mode must block direct writes, shell writes, writing MCP, hook subprocesses, nested workers, queued calls and inline skill shell. Read-only operations must remain usable under the declared network policy.

Race tests cover plan approval versus edit, trust revocation versus spawn/open, symlink replacement, `/cd` versus tool launch, policy apply versus restart, duplicate approvals from two clients and disconnected approval dialogs. Test cancellation at prepare, commit, spawn and result publication. Kill the host during persistence and prove old-or-new state with no partially active grants. A sandbox process that fails to terminate must remain tracked and prevent a false successful shutdown report.

Use isolated test homes and dedicated sockets with `JCODE_TEST_SESSION=1`. Real OS qualification must attempt outside-root writes, descendant escapes, inherited descriptors, network egress, proxy bypass and missing dependency startup. Required sandbox failure must produce no child process. Keep test credentials synthetic. Tenant isolation tests use two independent workspaces and principals with colliding operation IDs and paths.

## Migration, rollout and rollback

Import existing safety settings with a versioned converter, exact source hashes, explicit unsupported fields and a reversible backup. Do not silently widen grants because an old syntax cannot be represented. Existing sessions retain a clearly identified legacy policy revision until converted, and cannot claim enforced plan mode before guard coverage is complete. Migration applies atomically and can be retried idempotently. Persisted pending approvals expire on schema change and must be requested again.

Roll out inventory/diagnostics first, then shadow evaluation on fixture and consenting test sessions, then enforce mandatory guards and qualified sandbox backends. Shadow mode never claims protection. Production cannot use a feature flag to skip an essential admission boundary. Rollback may restore the old UI and parser but cannot convert mandatory containment into an unannounced unrestricted launch. A reader encountering a newer grant schema fails closed and provides recovery instructions.

Record operation ID, decision reason code, revision tuple, backend capability, approval latency, hook timeout, denied bypass category, revocation lag and active process count. Redact arguments, paths and transcript content by default. Expose per-host policy status and an admission coverage report. Alert on executable adapters without guard registration, sandbox launch mismatch, orphan processes and stale-revision acceptance. Define numeric latency and resource budgets from representative measurements before freeze, then enforce them in phase 11.

## Shared-file locks and phase boundaries

During parallel domain work, this track adds isolated policy/sandbox modules and domain tests and performs the domain-service bindings needed for real admission qualification. Shared files `agent.rs`, `tool/mod.rs`, `tool/registry.rs`, `server/runtime_commands.rs`, session/protocol definitions, `commands_dispatch.rs`, `input.rs`, ACP and shared manifests require a named owner and serialized patch queue established at `M0`, with exact module-level ownership. Phase 09 reconciles the final contracts. Phase 10 controls authoritative all-client cutover, not the first opportunity to bind a real effect guard. Track 04 owns extension preparation code, this track owns the final guard, and track 02 owns session commit. No two tracks independently patch the same admission or persistence route. Phase 10 integrates those reviewed patches in dependency order and validates every client after each protocol revision.

## Handoffs, locks and production gate

Track 01 supplies shared command envelopes in `crates/jcode-protocol/src/command/` through milestones `K1/K2/K3`, with session contracts `S1/S2/S3` and client work `U1/U2/U3`. Do not create duplicate command descriptors in the policy packages. Availability is a safe visibility/callability projection, never authorization. Phase 00 owns the generated ownership manifest convention. Domain manifests include the compiler module tree and reviewed inbound consumers, with deterministic stale/unknown/cycle/size checks.

Track 01 owns command names, busy-state scheduling, descriptors and availability envelopes. Track 02 owns session CAS and persistence transactions. Track 04 owns extension/guidance snapshot preparation and calls admission for execution. Track 05 consumes attenuated grants for durable work and owns job cancellation integration. Track 06 consumes policy receipts for tool workflows and artifacts. Track 07 owns authenticated remote delivery and external host identity. Track 08 supplies provider capability facts, not policy authority. Provider activation consumes `PolicyDecision` and `AdmissionReceipt`; restrictive native execution requires attested and qualified enforcement across native Bash/read/tool paths, otherwise activation returns unsupported before launch. Migration tests cover omitted-mode bypassPermissions and explicit instance-argument precedence. Output styles and provider prompt settings cannot weaken effective policy or guidance precedence. All names remain provisional until phase 09 resolves collisions and freezes serialized schemas.

Freeze blockers are a reconciled baseline call graph, complete greater-than-500-line review, all adapter enforcement coverage, exact rule precedence, supported classifier backend decision, qualified sandbox capability per supported OS, trust identity semantics and Desktop/service owner acceptance. Unknowns must become evidence-backed decisions before implementation freeze. An unsupported vendor capability may have a defined unavailable state, but an essential Jcode execution boundary cannot be deferred behind that state.

The production gate requires phase 09 signed contracts, phase 10 all-client and external work package completion, phase 11 real enforcement and restart qualification, migration rehearsal and rollback rehearsal, and phase 12 redacted operational dashboards plus incident/runbook ownership. Downstream artifacts are `policy-contract.schema.json`, rule grammar and compatibility matrix, executor admission inventory, sandbox containment matrix, ownership graph, directory transaction protocol, policy migration fixtures, client route matrix, qualification evidence and release/rollback runbook. These are planned deliverables, not files claimed to exist today.
