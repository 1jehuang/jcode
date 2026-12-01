# Phase03 policy implementation

Owner: policy enforcement lane. Whole phase03 remains open.

Implemented source so far:

- `tool/policy/session.rs` extracts Agent-owned tool ceilings from Registry. SDK enabled lists are an additional ceiling, denies compose by union, and custom callbacks receive no exemption. Owner destruction retains restrictive state and cannot clear a successor registration.
- `tool/policy/mod.rs` owns revisioned normal/planning state. Registry checks initial arguments and current policy again after awaited input transforms and pre-tool gates immediately before local or remote dispatch. Planning allows reviewed local inspection adapters and batch children which re-enter Registry. Arbitrary shell, MCP calls, SDK callbacks and unknown effects fail closed.
- `agent/planning.rs` uses Session's transactional metadata setter, restores runtime mode from saved state, and rejects providers whose native effects bypass Registry. Existing ordinary sessions with empty restrictions remain supported.
- Existing local `/plan` saves and installs planning mode before queuing its prompt. The remote route sends typed `SetPlanningMode` and waits for daemon acknowledgement before prompt launch. Unknown outcomes do not launch work. Daemon selects the attached session, never a caller-supplied session ID.
- `backend_planning.rs` isolates handshake behavior and preserves unrelated events for FIFO replay under a count cap and deadline.

Validation status: exact owned files parsed/formatted with rustfmt. Root owns the single Cargo queue. No Cargo command, commit or push run by this lane. Initial Registry effect tests cover write denial before parent creation and ordinary-mode writes, stale Agent owner destruction, and native-provider rejection. Dromedary owns persisted-mode legacy/default/rollback/loader tests. Puppy owns typed request serde/id tests.

Continuation source implemented (2026-11-30, awaiting root Cargo): removed `execute_internal` entirely and wired closed `McpManagementAction::{Inspect,Connect,Disconnect}` through inventory and authenticated MCP adapters. Management rechecks planning after its awaited adapter lock. Added real subprocess transformed-memory and awaited pre-tool revocation fixtures, batch child/nested-batch effect checks, SDK ceiling/disconnect no-write checks and typed management invocation counts. Added socket acknowledgement fixtures for matching IDs/FIFO replay, disconnect unknown outcome and missing attachment. Remote handshake now bounds aggregate deferred serialized bytes, not just each event. Exact owned edits parsed/formatted with rustfmt. Root requested filters: app-core `tool::policy::tests` (8), `registry_execute_pre_tool_hook_blocks_and_allows` (1), TUI `backend_planning::tests` (3). These counts are expectations, not executed-pass claims. No Cargo, staging, commit or push by this lane.

Boundary: current guarantee is final Registry dispatch-time re-evaluation, not an OS filesystem sandbox, root-grant identity enforcement, or effect-time revocation across awaits inside Tool::execute. Full phase03 still requires durable grants, immutable plan approval, actual sandbox backend qualification, authenticated worker leases/final worker guards, hook authority and bounded process cleanup, directory transactions, and active effect cancellation acknowledgements. SDK runtime overlays already block automatic reload while present; no restart persistence claim is made for those in-memory overlays.

Extraction review: reviewed existing embedded policy and complete Registry responsibilities before extracting cohesive owner/session policy. New policy modules stay below 500 lines. Registry, Agent turn_execution, protocol wire, server lifecycle and TUI backend/key handling remain large integration adapters with narrow changed bodies. Their further cohesive extraction belongs to their runtime/transport ownership, not arbitrary line-count splits in this lane. Header dependency direction is recorded on each new module.

## P03-02 executable route inventory (2026-12-01, policy lane)

Line numbers are for the working tree at this entry. "Final guard" means `Registry::admit_session_action` (`tool/policy/execution_guard.rs`) runs on the final, transformed arguments with no await before dispatch.

| Route | Entry (file:line) | Admission | Final args before effect |
| --- | --- | --- | --- |
| Registry dispatch | `crates/jcode-app-core/src/tool/mod.rs:724` `Registry::execute` | Guard at entry `:771` (fail fast before hooks), again at `:850` | Yes. `:800` transform hook and `:814` pre_tool gate rewrites happen first; `:852` remote / `:854` local dispatch follows with no await |
| Model turns | `agent/turn_execution.rs:1402`, `agent/turn_streaming_mpsc.rs:1843`, `agent/tool_handoff.rs:63` | Registry route. `Agent::validate_tool_allowed` (`turn_execution.rs:1455`) is an extra, earlier check | Yes, via Registry |
| Client-issued tool call | `server/client_actions.rs:391` | Registry route | Yes |
| Slash runtime commands | `server/runtime_commands.rs:106` (swarm spawn), `server/runtime_ssh_host.rs:511` (selfdev) | Registry route | Yes |
| Harness binary | `src/bin/harness.rs:181` | Registry route | Yes |
| Batch children | `tool/batch.rs:281` | Parent `batch` is `NestedRegistry`; each child re-enters Registry | Yes per child |
| Codemode children | `tool/codemode.rs:67` | Parent `codemode` is `Delegation` (denied in planning); children re-enter Registry | Yes per child |
| Subagents / swarm | `swarm` tool, `runtime_commands.rs:106` | `Delegation`, denied in planning. Child sessions run their own Registry | Child grant inheritance is not yet persisted (open, P03-03 wiring) |
| SDK callbacks | `tool/sdk.rs:329` `CallbackTool`, created in `Registry::execute` | Guard with `custom=true`; planning denies all custom tools; SDK enabled/disabled lists are extra ceilings | Yes |
| SDK override of deferred MCP | `tool/mcp.rs:469` | Re-enters Registry under the custom name | Yes |
| Eager MCP proxies `mcp__*` | Registry route | Category `Mcp`, denied in planning | Yes |
| Deferred MCP `mcp_call` / unified `mcp action=call` | `tool/mcp.rs:405` alias check, `:474` `call_tool` | Registry guard on the surface name, then `session_mcp_alias_is_allowed` / `mcp_dispatch_is_allowed` on the underlying identity | Yes; tool-local check on the passed-through final args. **Bypass closed**: the underlying identity check skipped the immutable grant ceiling. It now uses `SessionToolPolicy::admits_mcp_identities` |
| Unified `mcp` surfaces | `tool/mcp.rs:676`, `:693` `ensure_mcp_action_allowed` | **Bypass closed**: grant ceiling now applies (`admit_mcp_surface`); a per-server grant no longer authorizes `mcp` management | Yes |
| Typed MCP management | `tool/policy/management.rs:13`; callers `agent/turn_execution.rs:1039` (inventory), `server/runtime_commands.rs:557` (user `/mcp`) | User/host authority, not model. Planning rechecked after awaited lock; only `inspect` allowed in planning. The MCP adapter applies session allow/deny lists. Session/grant ceilings are not otherwise applied (documented limit) | Closed action set, not model arguments |
| Same-effect delegation inside an admitted tool | `tool/apply_patch.rs:99` -> patch, `tool/panel.rs:124` -> side_panel, `tool/mcp.rs:678/685` -> search/call | Covered by the parent's admission; same category | n/a |
| Remote execution worker | runtime side `tool/remote_exec.rs:248` after the final guard; worker side `:408` -> `execute_local` `:474` | Runtime guard only. The worker runs `Tool::execute` without policy by design; the transport (`sh -c $JCODE_EXEC_WORKER`, `:135`) is trusted | Runtime awaits worker client setup after admission, and rewrites only `run_in_background`/`timeout` for background bash. Policy changes in that window are not rechecked (open) |
| Bash risk gate | `tool/bash.rs:876` `destructive_command_refusal` | Tool-local advisory classifier inside an admitted `Process` call. The Confirm level accepts model justification text; that is model reflection, not human approval. The policy guard never reads `justification`/`confirmed` fields (test `model_justification_never_substitutes_for_approval`) | n/a |
| Hooks (transform, pre_tool, post_tool) | `crates/jcode-base/src/hooks.rs:196`, `:417`, `:548`; spawn in `hooks/process.rs:64`, plugin `hooks/plugin_hooks.rs:367` | User-configured subprocesses. They run before final admission and also in planning mode. Rewrites are re-admitted; hook output cannot grant | Rewritten args are re-admitted. **Open**: planning does not block hook subprocesses (hook authority is out of this lane's scope) |
| User `!` shell | `server/client_actions.rs:201` `handle_input_shell` -> `:217` spawn | User-typed command, no model policy, runs in planning too | Out of scope (server); documented |
| Skill expansion | `skill_manage` (`InspectActions(list, read)`); slash skills in `jcode-base/src/skill` | `load` denied in planning. No shell execution found in skill expansion (`rg Command::new crates/jcode-base/src/skill*` is empty). `allowed-tools` is still inert metadata | n/a |
| Native provider effects | `agent/planning.rs:35` -> `ensure_provider_execution_supported` (`tool/policy/mod.rs:72`) | Restrictive policy rejects provider-owned native effects before launch | n/a |
| Host subprocesses outside tools | `ssh_remote.rs`, `update.rs`, `server/reload*.rs`, `ambient/runner_cycle.rs`, selfdev build queue | Host or user lifecycle operations, not model routes. Scheduled ambient turns use Registry | Not model-argument driven |

### P03-02 changes

- `tool/policy/execution_guard.rs` (new): `AdmissionCategory` plus `admission_category(name)` for every built-in, the `mcp__` prefix and the opt-in names. Planning now derives from categories (`Inspect`, `NestedRegistry`, `InspectActions`) and admits exactly the same set as before. `admit_session_action` moved here unchanged and is documented as the single guard.
- `tool/mod.rs`: removed the duplicate allow/deny block after the entry guard (identical to the guard). The three MCP identity helpers now delegate to `SessionToolPolicy` in `tool/policy/session.rs`, which adds the grant ceiling. Net -60 lines, no new await.
- Behavior change (closing a bypass, within existing ceiling semantics): grant denies now apply to deferred MCP identities and unified MCP surfaces. A grant that names only per-server tools no longer authorizes unified `mcp` management.
- Coverage test `guard_tests::every_registered_builtin_tool_has_an_admission_category` builds the real `Registry::new` under an isolated JCODE_HOME, enables desktop, ask_user, selfdev and ambient registrations, and fails on any uncategorized tool. Limit: config-gated `codemode`/`integration_tools` and MCP are asserted from a fixed list, so a new config-gated tool is only caught if added there.
- Runtime does not deny uncategorized tools in normal mode. Tests and embedders register arbitrary fixtures, so planning is the fail-closed point.

### P03-03 grant store (foundation only)

`tool/policy/grant_store.rs` (new) is a file-backed store at a caller-supplied path with lifetimes `OneUse`, `Session` and `Persistent`, optional TTL expiry, an exact canonical-argument SHA-256 binding, revocation by id or session, and an attenuation check against the session `PolicyGrant` at issue and again at consume. Every mutation is a process-mutex plus Unix `flock` read-modify-write published with `storage::write_json_secret` (temp file, fsync, rename, owner-only permissions; the parent directory is chmod 700). A missing file is empty. A corrupt or unknown-version file is an error and is never replaced from `.bak`, which could resurrect consumed one-use grants. A one-use grant is removed durably before it is returned. `actor` must be a host-authenticated principal; nothing builds a request from model output.

Limits: not wired into Registry admission yet. There is no `ask` outcome, approval broker, plan-version binding or revocation notification to running jobs. Non-Unix hosts serialize only within one process.

### Validation (2026-12-01)

- `scripts/dev_cargo.sh test --locked -p jcode-app-core --lib tool::policy`: 18 passed, 0 failed, run 3 times in a row. Five Registry-executing policy tests now take `storage::lock_test_env`. Without it, the hook env vars set by sibling tests raced and broke `planning_denies_write...` and `batch_children_reenter...` once.
- `scripts/dev_cargo.sh test --locked -p jcode-app-core --lib mcp`: 70 passed, 1 failed. The failure is `tool::tests::sdk_tests::sdk_nested_alias_and_deferred_mcp_use_callbacks`, and it predates this lane: `admit_session_action` is byte-for-byte the HEAD logic. Under P2, the SDK `enabled` list is an additional ceiling that custom callbacks do not bypass, so the test's custom `shell_exec` is denied while `Agent::validate_tool_allowed` exempts custom names. Root must choose a semantics: either custom callbacks are exempt from their own owner's enabled list, or the test changes.
- `... --lib registry_execute`: 2 passed (pre_tool hook block/allow, policy after alias resolution). `... --lib tool::tests::test_batch_resolves`: 2 passed alone.
- The full `... --lib tool::tests` run did not finish: SDK tests holding `lock_test_env` hung for more than 60 s, and I killed it after about 10 minutes. The unlocked `test_batch_resolves_*` tests failed there but pass alone. Treat both as a pre-existing suite interference and hang, not as evidence for or against this change.
- `rustfmt --edition 2024` on the policy files. `tool/mod.rs` edits were formatted by hand, because rustfmt on that file recurses into other lanes' modules.
- `python3 -m scripts.architecture.check --only` on the tracked policy files reports no header errors. The remaining errors are pending staging (new files are untracked) and stale inventory-ledger rows (root's `--write-ledger`).
