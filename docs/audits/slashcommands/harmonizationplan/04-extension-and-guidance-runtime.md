# 04. Extension and guidance runtime

Status: proposed domain contract with delegated baseline source evidence, pending phase 09 convergence and runtime qualification. Planning baseline is `27477f0df7`. The delegated annex reconciles current baseline paths; the earlier audit table remains labeled with its original evidence boundary. This plan does not claim a runtime validation pass.

## Scope and owned command families

This parallel track owns `/skills` and dynamic skill/custom-command invocation, `/reload-skills`, `/skill-doctor`, `/plugin`, `/plugins`, `/marketplace`, `/reload-plugins`, `/mcp`, `/init`, `/import`, instruction views and reload under `/memory`, and authoring guidance for `/plugin-authoring`, `/workflow-authoring`, `/run-skill-generator`, `/team-onboarding`, `/cowork-plugin`, `/cloud-plugins` and `/update-config`. It owns MCP prompt and server-skill contributions, supported import formats, provenance, schemas, validators, local and remote extension snapshots, and guidance loading. Track 03 owns permission decisions, trusted discovery roots and hook execution authorization. Track 05 owns workflow execution and recipe runtime. Track 06 owns artifact guidance content and publication. Track 07 owns sharing and remote service adapters. Track 08 owns provider/account capabilities. Those dependencies are implementation packages with acceptance tests, not deferred essential functionality.

`/memory on|off|status` retains its session-memory meaning. New instruction views must distinguish files on disk, instructions captured in a session, and stored model memory. Phase 09 freezes explicit subcommands and resolves the name collision. `/reload-memory` remains an unconfirmed vendor spelling. A new Jcode instruction reload operation must be documented under a chosen canonical name without claiming vendor parity. `/pause-memory`, `/memory-pause` and `/toggle-memory` are recorded disabled vendor declarations, not evidence of an available account-memory service.

Authoring commands load versioned Jcode reference packages and validators. They never execute example code merely by loading documentation. A Claude mod entry point is classified as incompatible executable code, with the exact declaration and supported Jcode migration path. Essential native extension execution must be complete. Arbitrary vendor in-process mod ABI compatibility is an explicit unavailable capability unless an adapter is qualified. `/cloud-plugins` and account-backed onboarding sharing require real authenticated service adapters or return `unavailable_vendor_service` with provider and reason. A local guide cannot pretend to be a remote published share.

## Recorded call paths and evidence

| Operation | Prior audit evidence and bounded conclusion |
| --- | --- |
| Local invocation | [input.rs:3733](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:3733) dispatches built-ins before skills. `:3774` resolves a skill, checks its override and loads it. Missing names may refresh. [invocation.rs:14](/Users/siavash/Projects/jcode/crates/jcode-base/src/skill/invocation.rs:14) selects one longest matching skill name. |
| Prompt expansion | [skill.rs:1349](/Users/siavash/Projects/jcode/crates/jcode-base/src/skill.rs:1349) expands arguments, skill directory and plugin root. [tool/skill.rs:191](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs:191) is a separate tool-loading route. These observations do not establish inline shell, fork-context, model routing or tool-policy enforcement. |
| Inventory UI | [state_ui.rs:1722](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui.rs:1722) opens skills. [skills_report.rs:3](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_skills_report.rs:3) reports loaded skills, not a complete historical cost/usage metric. |
| Plugin management | [plugin_command.rs:9](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/plugin_command.rs:9) parses management operations and scopes. [state_ui.rs:1696](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui.rs:1696) opens plugin UI and blocks laptop-local SSH management. [plugin_commands.rs:1](/Users/siavash/Projects/jcode/crates/jcode-base/src/skill/plugin_commands.rs:1) treats command content as inert prompts and model/tool metadata as metadata. |
| Plugin refresh | [plugin_mcp_refresh.rs](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/plugin_mcp_refresh.rs) and [plugin_reload.rs](/Users/siavash/Projects/jcode/crates/jcode-base/src/mcp/manager/plugin_reload.rs) are separate refresh mechanisms. [state_ui_runtime.rs:35](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_runtime.rs:35) refreshes client skill state. Prior evidence did not establish one complete reload transaction. |
| MCP connected path | [key_handling.rs:510](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/key_handling.rs:510) forwards MCP management. [runtime_commands.rs:161](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/runtime_commands.rs:161) selects the runtime operation and `:549` implements status, reconnect, enable/disable, auth and project approval. [tool/mcp.rs:607](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/mcp.rs:607) is another API. |
| MCP fallback | [state_ui_info_helpers.rs:14](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_info_helpers.rs:14) reports bare-command counts, not connected argument parity. |
| Guidance | [prompt.rs:1038](/Users/siavash/Projects/jcode/crates/jcode-base/src/prompt.rs:1038) loads global and ancestry instructions. [agent.rs:353](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/agent.rs:353) captures bootstrap instructions as a stable session snapshot. [commands.rs:1801](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1801) changes memory behavior rather than editing instructions. |
| ACP | [acp.rs:1960](/Users/siavash/Projects/jcode/src/cli/acp.rs:1960) resolves skills, `:1984` advertises skill names with exclusions, and `:2011` parses only model/models/effort built-ins. This is a separate adapter. |

Inputs are [workflow map](/Users/siavash/Projects/jcode/docs/audits/slashcommands/04-workflow-and-extensibility-map.md), [client behavior](/Users/siavash/Projects/jcode/docs/audits/slashcommands/06-resolution-and-client-behavior.md), and the [individual command reports](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/). Public vendor references are [skills](https://code.claude.com/docs/en/skills), [plugins](https://code.claude.com/docs/en/plugins), [plugin CLI](https://code.claude.com/docs/en/plugins/cli-reference), [MCP](https://code.claude.com/docs/en/mcp), [memory](https://code.claude.com/docs/en/memory), [hooks](https://code.claude.com/docs/en/hooks), and [workflows](https://code.claude.com/docs/en/workflows). Installed registration, documentation, source paths and executed runtime behavior are separate evidence classes. No user plugin, server, memory or skill was modified for this plan.

## Delegated baseline evidence and protocol limits

The [retained investigator annex](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/research/policy-extension-runtime.md) records inspected checkout `27477f0df78190e50b3f2d737e7c6fec90495321`, full entry-to-effect chains, bounded searches, external references and the extraction ledger. It is part of this plan's evidence, not a runtime pass. Source-observed imported profile restrictions are ignored at [agent_profile.rs:101](/Users/siavash/Projects/jcode/crates/jcode-base/src/agent_profile.rs:101), with notice at `:121`. [tool/skill.rs:131](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs:131) loads text; inspected `allowed_tools` consumers report metadata without installing a grant ceiling. E04-03 must enforce supported fields through track 03 or block activation with precise diagnostics.

MCP project approvals persist by canonical project/server name at [protocol.rs:863](/Users/siavash/Projects/jcode/crates/jcode-base/src/mcp/protocol.rs:863), setter [1040](/Users/siavash/Projects/jcode/crates/jcode-base/src/mcp/protocol.rs:1040), fresh state [1064](/Users/siavash/Projects/jcode/crates/jcode-base/src/mcp/protocol.rs:1064). [manager.rs:638](/Users/siavash/Projects/jcode/crates/jcode-base/src/mcp/manager.rs:638) calls tools, checks refusal at [730](/Users/siavash/Projects/jcode/crates/jcode-base/src/mcp/manager.rs:730) and fresh approval at [741](/Users/siavash/Projects/jcode/crates/jcode-base/src/mcp/manager.rs:741). Existing checks are real but not digest-bound and do not revoke an already started effect. The setter's read-modify-write requires interprocess concurrency control. [client.rs:335](/Users/siavash/Projects/jcode/crates/jcode-base/src/mcp/client.rs:335) filters a copied environment, then `:341` builds a process without clearing inherited values. E04-04 must test the actual child environment with canaries, not only the filtered map.

Existing plugin refresh compares registry bytes at prompt boundaries and retries lock contention later. Hook discovery is fresher than MCP proxy refresh, so publication and security revocation currently have different timing. E04-02 separates immediate admission revocation from deferred snapshot rebuilding. Existing schema cache fingerprints are cache keys, not cryptographic trust identities. Cache scoping must include endpoint/auth identity/project/server digest and explicit refresh must bypass fresh caches while retaining last-good data on failure.

The annex found capability structs but no end-to-end typed prompt/resource consumers or tools/list_changed publication in its bounded paths. Implement them as new functionality. Authoritative MCP references are pinned to `2025-11-25`; inspected remote negotiation ends at `2025-06-18` and stdio advertises `2024-11-05`. Negotiate exact versions and capabilities, with explicit unsupported results. The investigator verified the official [MCP skills extension overview](https://modelcontextprotocol.io/extensions/skills/overview), SEP-2640 Final, and its published [beta specification](https://skills.extensions.modelcontextprotocol.io/specification/beta/skills), accessed 2026-11-30. It targets base protocol `2026-07-28` or newer and remains separate from core 2025 primitives. Current Jcode negotiation cannot claim this extension until upgraded and qualified. Negotiate server/discover resources capability plus `extensions["io.modelcontextprotocol/skills"]`; optional `directoryRead` defaults false. Implement `skills/list`, `skills/get` and authorized `resources/read`, including required request `params._meta`, complete results, TTL/cache scope and pagination. Identity is originating server plus URI. Validate verbatim frontmatter, manifest resource URI/digest/size or explicit dynamic form. Verify `sha256:` digest and size on every read. Approval binds the full manifest and any add/remove/change revokes it. Listing and generic resource reads never activate skills or eagerly download support resources. Pin the extension schema revision in E04-01 and qualify capability/SDK coverage in E04-04. Server resources never automatically grant host filesystem access, and annotations never authorize effects.

## Proposed modular tree and reuse boundaries

```text
crates/jcode-extensions/src/
  lib.rs
  identity.rs
  capability.rs
  provenance.rs
  schema/{skill,command,plugin,hook,agent,diagnostic}.rs
  discovery/{roots,filesystem,legacy_commands,plugins,mcp}.rs
  registry/{snapshot,collision,publication,lease}.rs
  invocation/{parse,arguments,prepare,inline_shell,fork,model_route}.rs
  reload/{plan,stage,commit,recovery}.rs
  import/{manifest,detect,codex,gemini,cursor,claude,apply,rollback}.rs
  authoring/{catalog,validate,examples}.rs
  telemetry/{usage,cost}.rs
crates/jcode-guidance/src/
  lib.rs
  source.rs
  discovery.rs
  precedence.rs
  snapshot.rs
  diff.rs
  reload.rs
  init.rs
  onboarding.rs
crates/jcode-app-core/src/extensions/
  service.rs
  mcp_adapter.rs
  hook_adapter.rs
  child_adapter.rs
  secret_adapter.rs
  publication_adapter.rs
```

The extensions package consumes inert source descriptions and publishes immutable snapshots. Guidance owns instruction discovery and precedence independently of extension execution. Application adapters supply authenticated services and runtime handles. Reuse existing skill substitution and discovery through compatibility facades, existing plugin installation/storage and MCP manager transports, and existing session bootstrap snapshots. Extract coherent responsibilities rather than moving the same large registry into a new crate.

### Concrete provisional contracts

| Contract | Required fields and invariants | Handoff |
| --- | --- | --- |
| `ContributionIdentity` | tenant, source kind, scope, canonical source identity, namespace, local name, content digest, schema version | Track 01 resolver and all contribution consumers |
| `ExtensionSnapshot` | monotonically versioned revision, contribution map, capability/support report, collision decisions, trusted-source revisions, component dependencies | All clients, model/tool catalogs and hook/MCP adapters |
| `InvocationPreparation` | contribution ID/revision, original and parsed arguments, inert expanded prompt, required effects, model request, fork request, inline actions, provenance | Track 03 admission, track 05 execution, track 08 model routing |
| `GuidanceSnapshot` | ordered sources and hashes, trust/scope, effective content, precedence explanation, session capture revision, budget diagnostics | Track 02 session creation/resume and `/cd` transaction |
| `ReloadPlan` | base revisions, staged component diff, tool/cache effects, removed identities, validation diagnostics, required permissions, commit/recovery strategy | Runtime service and all-client publication |
| `ImportManifest` | immutable source hashes, parser versions, field mapping, supported/unsupported/blocked status, destination diff, credential references, conflict decisions, rollback journal | Preview/apply CLI, UI and migration tooling |
| `SecretRef` | opaque tenant/principal-bound vault identity, allowed service binding and expiry, never the credential value | MCP transport, remote apps and track 07 connection adapters |
| `ExtensionAvailability` | available/unavailable/quarantined/disabled/pending_auth, machine reason, owning service, supported routes, provenance and remediation | Track 01 shared command availability |

Track 01 owns lexical command parsing and built-in precedence. This track supplies namespaced dynamic contributions and an invocation parser for its own argument schema. Built-ins cannot be silently replaced. A collision has a stable qualified name, source and precedence explanation. Phase 09 freezes exact namespace escaping, Unicode normalization and alias collision decisions. MCP prompts, MCP skills, local skills and plugin commands remain different kinds even if menus render them similarly.

## Supported schema and execution contracts

Publish machine-readable schemas with version negotiation and a field-level compatibility matrix for native and imported skill frontmatter, legacy command Markdown, plugin manifests, hooks, agents, MCP configuration and guidance imports. Every field has one explicit result: enforced, executed by an owned adapter, inert descriptive metadata, unsupported, or rejected. Unknown execution-affecting fields block activation of the affected component. Preserve their raw representation in diagnostics and migration evidence. Do not silently discard them.

The skill contract covers descriptions, argument hints and substitution, positional arguments, quoting, directory/plugin-root variables, allowed tools, model request, user/model invocation eligibility, hidden/menu visibility, fork context and inline shell. Slash, tool and MCP-origin invocation share preparation and argument delivery. Bare invocation behavior is explicit and consistent. Separate loading reference text from starting a model turn. A tool restriction attenuates effective grants through track 03, never expands them. Model selection is a negotiated request through track 08 with an unavailable result when the requested backend cannot satisfy it.

Inline shell is parsed into an executable preparation, shown in preview and admitted before execution. Discovery, menu generation, schema validation and import dry-run never execute it. Handle output limits, secrets, failure status, cancellation and exact insertion rules. `PreSkillShellCommand` is an explicit supported event with a schema version. An unknown event cannot be treated as a post-execution advisory notice.

Fork execution uses track 05 child creation with explicit inherited guidance snapshot, arguments, model capability and attenuated grants. Fork output has a bounded result contract and child cancellation ownership. It cannot leak parent credentials or grant authority merely because the skill asks for a different context.

MCP has separate tool, prompt, resource and skill capabilities. Implement discovery/list/get and dynamic change publication according to the negotiated protocol. A prompt call uses typed arguments and preserves role/content types, resource references and provenance. Treat returned instructions as untrusted content within the authorized session. MCP server-provided skill schemas must be validated and namespaced. A server reconnect cannot change a contribution identity unnoticed. Auth status is inspectable without opening a browser. `all` operations return per-server results and never restart a healthy server unnecessarily.

Hook components are validated and staged here. Track 03 defines event blocking and admission semantics. The support matrix must include command, HTTP, MCP, prompt and agent handlers, synchronous and asynchronous behavior, matchers, timeout and lifecycle events. Required lifecycle coverage includes session start/end, pre/post tool, failure/cancellation, skill expansion, directory addition and any task/workflow events accepted by the native schema. Unsupported vendor-only events receive explicit diagnostics. Hook removal must revoke new admission even if an old extension snapshot remains leased by a running turn.

Plugin authoring uses Jcode schemas, package layout, actual command/tool extension APIs, dependency rules, test fixtures and publishing metadata. Native executable contributions require an authenticated capability API and owned worker/process lifecycle, rather than arbitrary in-process imports. API version mismatch blocks activation with an exact diagnostic. Every distributed authoring example is built or executed as appropriate in isolated acceptance tests. Workflow guidance consumes the final track 05 resume/cancellation API. Recipe generation records steps that actually passed clean-environment validation, readiness and cleanup, and never commits without an authorized workflow action.

## Atomic publication and lifecycle

Discovery stages inert content into a candidate snapshot. Validation computes collisions, trust changes, executable component requirements and tool/model catalog invalidation. Consumers prepare resources before commit. A single durable revision publishes the accepted component set. Clients receive a revisioned diff or fetch the full snapshot after a gap. Existing turns lease a snapshot, but revoked authority is checked against current policy at admission. A lease preserves text consistency, not permission.

Define the transaction unit as a component plus its dependency closure. Unrelated valid components may commit while a malformed component retains its last-good version, with a result that names partial success. Dependent components never mix incompatible versions. Explicit disable/uninstall is a security withdrawal and cannot retain active old hooks or new tool admission under a last-good fallback. Track active MCP sessions and subprocesses through draining, forced cancellation, cleanup and restart recovery. Removed items disappear from completion, model catalogs and invocation routes together at the declared publication revision.

`--force` is a typed acknowledgement of concrete tool/cache/session consequences, not a blanket bypass of schema, trust or policy. Before freeze, define which ongoing calls drain and which are cancelled, what provider cache resets occur, and what each client sees. Repeated reload with the same content is idempotent. Concurrent reload/install/disable operations use expected revisions and return a conflict rather than overwriting each other.

Shutdown stops admission, cancels owned preparation, drains bounded active work, persists the current revision/journal and closes owned transports. Restart recovers committed snapshots, rolls back uncommitted staged resources and reauthenticates secret references. A failed transport close remains tracked as incomplete cleanup. Never report a complete uninstall while an owned executable component remains active.

## Guidance, initialization and import

Guidance discovery preserves global, project-ancestry and nested-file provenance with canonical identities, cycle detection, file-size limits and explicit precedence. `/add-dir` does not discover instructions. `/cd` receives a prepared guidance diff through track 03 and commits it with track 02 session state. Existing conversation provenance stays visible after a move. Resume retains its captured snapshot unless the user selects a validated reload. Reload shows exact added/removed/changed sources and when they take effect.

`/init` creates a reviewable starter proposal for `AGENTS.md`, skills and selected configuration. It detects existing instruction formats, preserves user content and never overwrites an unrelated file. Apply uses expected hashes and create-new or explicit merge semantics. `/update-config` uses the same typed diff/apply service, not free-form model edits masquerading as validated settings. `/memory` inspection and stored-memory deletion use separate storage adapters and scopes. Track 02 owns memory persistence changes.

`/import` supports versioned adapters for Codex, Gemini, Cursor and Claude source families. Detect instructions, nested rules, MCP, agents, commands, skills and settings. Dry-run reads only an explicit source scope and writes nothing. Preview names exact source/destination files, supported fields, conflicts, executable hooks, unsupported metadata, secret exclusions and any live activation. Imported credentials become user-approved vault references, never tracked values. File reuse via references requires canonical-path and trust validation. Apply rechecks all hashes and policy, journals changes and publishes only after validation. A stale source or destination aborts before partial activation. Rollback restores only owned changed files with hash checks and preserves subsequent user edits.

`/team-onboarding` selects an explicit project/tenant and bounded history window, lists sources and produces a redacted local draft. A separate publish operation invokes track 07 sharing with reviewable payload, authenticated target, ACL, expiry and revocation. Full product completion includes that service package if sharing is selected as a supported feature. Vendor account links are unavailable unless a supported account adapter exists. `/cowork-plugin` is recorded model-facing hidden host guidance, not an ordinary user slash-menu promise. A native Jcode authoring guide stays model-facing unless its descriptor deliberately enables user invocation. `/cloud-plugins` selects forwarding of enabled local plugins into cloud sessions. Implement a content-addressed forwarding manifest with plugin versions, component support, user/project scope and remote host identity. Preview the exact transferable file set and exclude credentials, personal paths and unsupported executable components. Track 07 owns authenticated transfer and remote activation acknowledgement. Forwarding off must produce an empty forwarded set, and reconnect must reconcile remote manifest hashes rather than silently reinstalling a changed local package.

## Dependency milestones

`E04-01` publishes provisional native/imported schemas and field compatibility during parallel preparation under summary milestone `E1`. Phase 09 reconciles these implemented contracts before client cutover and is not an upstream dependency of this track. `E04-02` qualifies versioned snapshots, dependency-closure publication and restart recovery. `E04-03` qualifies shared invocation preparation with P03-02 admission and P03-03 grant attenuation. `E04-04` qualifies MCP contributions, connection identity and tenant-bound secret/environment isolation. `E04-05` qualifies guidance, initialization/import and directory transaction integration with P03-05. Durable workflow execution depends on E04-03. Remote apps and MCP service adapters depend on E04-04.

The canonical graph separates guidance preparation under `E2` from the trusted directory transaction under `PD`. `E04-05` publishes a prepared snapshot without committing directory state, then `PD` binds it to track02 persistence and P03-05 authorization. `E3` qualifies that completed integration. Core extension invocation never waits on the directory commit it helps prepare.

MCP subprocess launch must construct an explicit environment from an allowlist and secret references, clear the inherited environment, and supply only the admitted values. Merely filtering a map is insufficient if the process builder still inherits ambient variables. Test parent-process sentinel secrets and unrelated provider credentials are absent in child environment and logs. Project approval binds canonical workspace identity, server transport/executable identity, arguments/environment references and configuration digest. A changed definition invalidates approval before launch or call. Active service capability leases consume track 03 revocation and cannot reconnect after restart with stale authority.

## Implementation steps and large-file extraction

1. Integrate delegated baseline call paths, online protocol findings and a complete transitive line-count inventory. Close schema, contribution precedence and MCP dynamic capability unknowns before freeze.
2. Define package contracts and fixture schemas. Add compatibility diagnostics before enabling imported executable fields. Extract identity/provenance and argument preparation from the existing skill registry through tested facades.
3. Extract immutable registry/publication and refresh transactions from client refresh, plugin management and MCP manager logic. Keep installation persistence separate from activation. Add restart journals and dependency-closure commit semantics.
4. Implement invocation adapters for slash/tool/ACP/MCP through shared preparation and track 03 admission. Add fork and model routing through tracks 05 and 08. Complete hook schema adapters with explicit handler/event support.
5. Implement MCP prompt and skill discovery/publication, typed argument handling, authentication status and per-server management fanout. Reuse existing transport/OAuth storage with secret references and tenant binding.
6. Implement guidance snapshots, diff/reload, initializer, field-preserving import and rollback. Wire directory changes to track 03 and persistence to track 02.
7. Add authoring references, validators, usage/context-cost diagnostics and clean-run recipe generation. Description tokens, loaded-body tokens, measured provider usage and estimates remain separate metrics. Visibility changes have explicit model/menu/user invocation semantics and managed-policy restrictions.
8. Deliver typed operations, descriptor contributions and fixtures to phase 09. Phase 10 migrates every client and separate repository. Phase 11 runs real protocol and restart qualification. Phase 12 publishes schemas, examples, migration tools and runbooks together.

The delegated annex's complete physical-line table and cohesive seams are incorporated into this track. It covers skill/plugin/hooks, all MCP transport/protocol/manager/OAuth/pool modules, tool skill/MCP adapters, shared turn loops, native providers and ACP, including oversized scenario tests. The annex's completed transitive supplement adds shared server/session/config/native-provider/TUI adapters and tests with exact counts and cohesive decisions. Phase 09 compares that observed ledger to the generated graph and records a responsibility/consumer/extraction decision for each additional affected file above 500 lines. Extract skill discovery, schema decode, argument expansion, snapshot storage and invocation orchestration into separate cohesive modules. Extract guidance ancestry/precedence from prompt assembly, MCP contribution discovery from transport management, plugin activation from installation, and publication from UI refresh. Keep facades for established consumers. Do not create another god registry or split files by arbitrary length.

Every new/modified code file starts with purpose and outbound module/file tree comments. Extracted reusable files also include inbound consuming file trees. The shared generated ownership graph records real module and cross-package edges and validates comment freshness in CI, including conditional backends and external client adapters. No large-file decision is considered complete without consumer mapping, extraction rationale and meaningful behavior tests.

## Client routes and external packages

| Client | Required route |
| --- | --- |
| Local TUI | Shared service for inventory, preparation, reload, install/import and guidance. Render diagnostics without embedding loader logic |
| Connected TUI | Server-owned management with revisioned snapshots, per-component progress and reconnect recovery |
| Disconnected TUI | Mark cached inventory stale. Perform only actions whose owning local service is available. Never mutate a laptop plugin for a remote session |
| SSH | Session-host extension/guidance actions, host-qualified paths and server-side auth. Viewer-only presentation remains local |
| CLI/headless | Structured list/status/validate/dry-run/apply/reload with exact grammar and noninteractive conflict results |
| ACP/editor/T3 | Advertise actual qualified command names, typed arguments, disabled reasons and revisions. Invocation and discovery use the shared registry |
| Desktop | Separate repository package for management dialogs, import diff, guidance provenance, auth status and revision/reconnect events |
| Remote/mobile/web | Track 07 tenant-bound service requests, host-owned activation, secret-reference status and approval handoff |

Desktop changes and service adapters require named owners and protocol acceptance fixtures in phase 10. Provider cache/tool publication integration must reach long-lived sessions. Menu freshness alone cannot prove the executor's registry updated. Any unsupported client path returns a structured reason and supported route rather than treating the input as a successful management command.

## Tests, security and failure qualification

Use fixture directories and protocol servers in isolated `JCODE_HOME` with `JCODE_TEST_SESSION=1` and dedicated sockets. Test native and imported fields, multiline/quoted/empty arguments, positional expansion, names with spaces, qualified collisions, Unicode/case differences, disabled/model-hidden/managed skills and bare invocations through both slash and tool routes. Too many chained skills or incompatible schemas must produce deterministic errors before any inline action.

Test discovery that contains inline shell, malicious symlinks, path traversal, nested plugin roots, cyclic guidance references and secret-bearing metadata. No discovery or dry-run may spawn a process or contact an unapproved remote host. Test policy denial of inline shell, restricted model requests, fork grants, misleading MCP read-only annotations and executable hook changes. Verify account/tenant A cannot enumerate tenant B contribution IDs, source paths, usage or secret handles.

Server-skill qualification also covers missing capability, base-version mismatch, incomplete/dynamic manifests, malformed SHA-256, size mismatch, frontmatter mismatch, changed resources after approval, TTL expiry, cache-scope separation, duplicate names on different originating servers and malicious resource URI redirection. Activation never follows from list/get or an unrelated resources/read. Cache keys bind tenant/auth identity, originating server and URI. Preserve manifest evidence on rejection and avoid eager downloading of supporting files.

Protocol fixtures cover tools/list changes, prompt list/get and arguments, server skills, reconnect/auth-required state, malformed payloads, unknown versions, partial server failures and dynamic removal. Compare client menus, model tool catalogs and actual invocation at the same revision. Test malformed reload retaining last-good components, disable revoking executable admission, dependency-closure rollback, concurrent imports, duplicate apply, cancellation during staging and crash immediately before/after commit. Restart must not repeat inline shell or a completed install side effect.

Run real client acceptance for local, connected, disconnected, SSH, headless, ACP, Desktop and supported remote routes. A missing external repository or service is a gate failure. Test shutdown timeout and orphan resource reporting, cache invalidation during active calls and two clients applying stale configuration. Recipe examples must reproduce from a clean environment and clean up only resources they own. Guidance reload/resume tests prove the exact applied snapshot, not just matching visible text.

## Migration, rollback and observability

Preserve existing source files and explicit overrides. Version the registry cache separately from user content. Convert prior plugin/skill inventories into identities with provenance and stable qualified names. Emit a collision report for any spelling whose semantics or precedence changes. Unsupported fields remain in migration evidence and cannot activate silently after an upgrade. Newly understood executable fields require a trust/policy review rather than automatic activation.

Roll out schema diagnostics and read-only snapshots, then common preparation, atomic publication and imported execution fields after enforcement qualification. Essential native functionality must ship in the complete product release. Flags stage exposure, not substitute for missing execution. Rollback restores compatible committed snapshots and original user settings with hash checks, rejects newer unsupported schema and keeps disabled executables disabled. Do not delete user skill sources or copied unsupported metadata during rollback.

Publish revision drift, prepare/commit/recovery duration, stale-client counts, contribution collisions, unsupported-field diagnostics, reload partial failures, MCP reconnect/auth state, cache resets, active resource leases, cancellation lag and orphan resources. Record structured identifiers and reason codes, with source content/paths/arguments redacted by default. Context-cost reports state estimation method and usage window. Establish numeric latency, inventory-size and resource limits using representative fixture/provider measurements before freeze and enforce them in phase 11.

## Shared-file locks and phase boundaries

Parallel work adds isolated extension/guidance modules, fixture packages and the real service bindings needed for domain qualification. Existing `skill.rs`, `prompt.rs`, `plugin.rs`, MCP manager, `agent.rs`, protocol/runtime commands, TUI `input.rs` and registry, ACP, shared dependency manifests and all Desktop adapters are shared integration files. `M0` assigns one patch owner per file/component and a serialized patch queue before domain implementation. Phase 09 freezes final adapter signatures, and phase 10 controls authoritative client cutover and migration. Domain service-backed qualification does not wait for that downstream cutover. Track 03 owns authorization, this track owns staged contribution content, and track 02 owns atomic session capture. Keep those responsibilities separate even when the current code shares one file.

## Handoffs and production gate

Track 01 command envelopes live in the proposed `crates/jcode-protocol/src/command/` modules. Extension descriptors implement that schema rather than creating a separate command API. Availability controls safe discovery and disabled reasons, never execution authorization. Phase 00 owns ownership graph generation conventions. Domain manifests include compiler module trees and reviewed inbound consumers, with deterministic stale/unknown/cycle/size validation.

Track 01 consumes `ContributionIdentity`, `ExtensionAvailability` and descriptor revisions, and owns collisions involving built-ins. Track 02 consumes `GuidanceSnapshot` and transaction journals for sessions and directory changes. Track 03 consumes execution effects and staged trust changes, and supplies admission receipts, grant attenuation and hook event semantics. Track 05 consumes fork preparations and supplies resumable workflow/recipe APIs through `W05-01`. Track 06 owns artifact guidance schemas and publication payloads through `A06-01`, including artifact revision/ACL bindings. Track 07 supplies connection identity, authenticated sharing/cloud adapters, continuation epochs and secret references through `C07-01`. Track 08 supplies negotiated model/capability routing. Phase 09 freezes names, serialized schemas, cache/tool publication effects, transaction boundaries and compatibility decisions. Tracks 01..08 implement and qualify real domain bindings against provisional upstream milestones in the [acyclic milestone graph](/Users/siavash/Projects/jcode/docs/audits/slashcommands/harmonizationplan/milestone-graph.json). Phase 09 converges final contracts before phase 10 performs authoritative all-client adoption. Final client cutover is separate from the cross-domain service integration needed to finish these tracks.

Freeze blockers are reconciled child evidence, complete transitive large-file decisions, native and imported field matrix, precise namespaces/collisions, supported MCP protocol versions and server-skill schema, guidance precedence, executable trust transitions, native extension capability API, transaction recovery semantics and named Desktop/service owners. Resolve each unknown with evidence and a signed decision before implementation freeze.

Production requires all supported schemas and native execution contracts implemented, all-client phase 10 acceptance, phase 11 crash/security/real-server qualification, no undisclosed component omissions, migration/rollback rehearsal, current ownership comments/graph and phase 12 operational ownership. Deliver `extension-contract.schema.json`, `guidance-contract.schema.json`, supported-frontmatter/component matrix, import manifests and fixtures, native extension API reference, tested authoring examples, dynamic contribution collision ledger, publication/recovery protocol, all-client route matrix, ownership graph and release/rollback runbook. These are required downstream deliverables, not claims that the artifacts exist today.
