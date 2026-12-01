# Phase03 policy implementation

Owner: policy enforcement lane. Whole phase03 remains open.

Implemented source so far:

- `tool/policy/session.rs` extracts Agent-owned tool ceilings from Registry. SDK enabled lists are an additional ceiling and denies compose by union. Custom callbacks declared by an SDK owner pass that same owner's `enabled` overlay (matching `Agent::validate_tool_allowed`); the base allowlist, disabled lists, the immutable grant and planning still apply. Owner destruction retains restrictive state and cannot clear a successor registration.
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

Limits: wired into Registry admission (see P2 completion below), but nothing in production issues grants yet. There is no `ask` outcome, approval broker, plan-version binding or revocation notification to running jobs. Non-Unix hosts serialize only within one process.

### Validation (2026-12-01)

- `scripts/dev_cargo.sh test --locked -p jcode-app-core --lib tool::policy`: 18 passed, 0 failed, run 3 times in a row. Five Registry-executing policy tests now take `storage::lock_test_env`. Without it, the hook env vars set by sibling tests raced and broke `planning_denies_write...` and `batch_children_reenter...` once.
- `scripts/dev_cargo.sh test --locked -p jcode-app-core --lib mcp`: 70 passed, 1 failed. The failure is `tool::tests::sdk_tests::sdk_nested_alias_and_deferred_mcp_use_callbacks`, and it predates this lane: `admit_session_action` is byte-for-byte the HEAD logic. Under P2, the SDK `enabled` list is an additional ceiling that custom callbacks do not bypass, so the test's custom `shell_exec` is denied while `Agent::validate_tool_allowed` exempts custom names. Root must choose a semantics: either custom callbacks are exempt from their own owner's enabled list, or the test changes.
- `... --lib registry_execute`: 2 passed (pre_tool hook block/allow, policy after alias resolution). `... --lib tool::tests::test_batch_resolves`: 2 passed alone.
- The full `... --lib tool::tests` run did not finish: SDK tests holding `lock_test_env` hung for more than 60 s, and I killed it after about 10 minutes. The unlocked `test_batch_resolves_*` tests failed there but pass alone. Treat both as a pre-existing suite interference and hang, not as evidence for or against this change.
- `rustfmt --edition 2024` on the policy files. `tool/mod.rs` edits were formatted by hand, because rustfmt on that file recurses into other lanes' modules.
- `python3 -m scripts.architecture.check --only` on the tracked policy files reports no header errors. The remaining errors are pending staging (new files are untracked) and stale inventory-ledger rows (root's `--write-ledger`).

## P2 completion (2026-12-01, policy lane)

Decisions from root, applied as given.

- **Fail-closed Agent drop.** A dropped Agent leaves its restrictive entry in place with no owner. A successor for the same session only attenuates through `PolicyGrant`. `agent_tests.rs` now asserts this: `agent_drop_retains_its_restrictive_session_tool_policy` (renamed from `agent_drop_removes_...`), `stale_agent_drop_preserves_successor_session_tool_policy` (stale drop leaves the successor's revision unchanged; the successor's ceiling is `{bash} ∩ {read}`, so both are denied) and `agent_clear_moves_tool_policy_registration_to_new_session` (the former ID keeps its restriction). Known limit: entries are never removed, so the in-memory policy map grows by one entry per restricted session until the daemon restarts.
- **SDK custom callbacks.** `session_tool_policy` (`policy/session.rs`) adds the config's custom tool names to that config's own `enabled` overlay only. Nothing else widens.
- **SDK test hang, root cause.** Three `rx.recv().await` calls in `tool/tests/sdk.rs` had no bound. When policy denied the callback, nothing was ever sent, and the SDK config kept the sender alive, so the channel never closed. The test then waited forever while holding the global `storage::lock_test_env` mutex, which blocked every other env-locked test. All waits now go through `next_event`, a 5 s timeout that fails the test instead. With the group no longer hanging, `test_batch_resolves_function_namespaced_tools` and `test_batch_resolves_oauth_names` (in `tool/tests.rs`) raced the SDK tests' `JCODE_HOME` swap; they now take `lock_test_env` too.
- **Grant store wired into admission.** `Registry::admit_session_action` takes a `final_dispatch` flag (two call sites in `tool/mod.rs`: entry `false`, final `true`). If the session allowlist, disabled list or SDK overlays deny a tool, the guard looks in the durable store at `$JCODE_HOME/policy/grants.json`. The entry pass only requires a live grant for that session and tool, so a transform hook can still produce the approved arguments. The final pass calls `GrantStore::consume` with the final arguments and the immutable ceiling; a one-use grant is removed durably before it admits. No grant, a store read error or a corrupt store keeps the original denial. The immutable grant ceiling and planning mode are checked after this and cannot be overridden.

Limits: no production code issues grants yet (no approval broker or ask flow). A matching `Session` or `Persistent` grant also admits, because `consume` returns it; it is not consumed. The entry pass ignores arguments, so a call with wrong arguments runs its hooks before the final pass denies it. A denied call reads the store only when `grants.json` exists; with no store file it is denied without locking, so denials never create `$JCODE_HOME/policy/` (root fix after tests left a lock file in the real home).

Tests (all with `scripts/dev_cargo.sh test --locked -p jcode-app-core --lib -- ...`, bounded by `timeout`):

- `tool::tests::sdk_tests agent_drop_retains stale_agent_drop_preserves agent_clear_moves tool::policy`: 29 passed, 0 failed, 0.86 s. The SDK group alone: 6 passed in under 1 s.
- New `tool::policy::tests::guard_tests::one_use_stored_grant_admits_exactly_one_matching_call`: no grant denied; wrong final arguments denied; approved arguments admitted once, then denied; revoked grant denied. Passes.
- `tool::tests`: 70 passed, 0 failed, 2 ignored, three runs in a row.
- `mcp registry_execute tool::tests tool::policy agent::tests`: 268 passed, 1 failed. The failure is `agent::tests::explicit_model_and_effort_on_empty_session_survive_reload_resume`, which passes alone and does not touch policy. It looks like the same kind of env interference, outside this lane.

Root must regenerate the inventory ledger (`python3 -m scripts.architecture.check --write-ledger`): rows for `execution_guard.rs`, `grant_store.rs` and `guard_tests.rs` are stale. `tool/mod.rs` changed by two arguments only (`false`/`true` on the two `admit_session_action` calls), so its size-exception hash needs refreshing.

## P03-05 access roots

What changed:
- New `tool/policy/roots.rs`: per-session, revisioned roots registry. Entries hold canonical path, dev/ino identity, `Read`/`Write` access and `config_discovery` (default false). `stage_add` canonicalizes, records identity, rejects non-directories and network filesystems (macOS/BSD `statfs` `f_fstypename` nfs/smbfs/afpfs/webdav via existing `libc` dep; Linux `f_type` magic), and lists hook/MCP/skill/instruction files without loading them. `commit(staged, expected_revision, trust_config)` rechecks identity and revision; any mismatch is `Conflict` and leaves roots unchanged. `inherit(parent, child, subset)` copies only a subset, never widening access. `roots_allow` returns `None` for sessions without roots.
- `execution_guard.rs`: explicit file-tool paths outside the working dir are denied when `roots_allow` returns `Some(false)`; sessions without roots are unchanged.
- `policy/mod.rs`: `mod roots;` only. Ownership records added for both new files.

Tests:
- `scripts/dev_cargo.sh test --locked -p jcode-app-core --lib policy::roots`: 7 passed, 0 failed.
- `scripts/dev_cargo.sh test --locked -p jcode-app-core --lib tool::policy`: 30 passed, 0 failed.

Limits:
- Network detection test uses the fstype classifier; no real network mount is exercised. Off Unix there is no dev/ino, so swap detection is unavailable there.
- Registry is in-memory, not persisted across restarts. No TUI `/add-dir` (phase 10). Trust of listed config files is a separate decision not implemented here.
- Root must regenerate the inventory ledger for `roots.rs`, `roots_tests.rs`, `execution_guard.rs`.

## P03-03 plan approval (2026-12-01, policy-p03-03-approval lane)

What changed:
- New `tool/policy/approval.rs`: per-session lifecycle normal -> planning -> approval_pending -> executing on top of the existing `session_execution_mode` Planning state (not duplicated). `enter_planning` sets Planning before the next admission. `propose` bumps a monotonic plan version, stores the sha256 digest of the plan text and the policy revision. `approve(session, version, digest, scope, actor, expected_session_revision)` checks version, digest, session revision and policy revision; on match it issues the scoped grants through `GrantStore::issue` (first production caller; one-use or session lifetime per scope) with the host-supplied human actor, then moves to executing. Any mismatch returns a typed stale/conflict `ApprovalOutcome` and issues nothing. `finish` (finish or cancel) revokes the plan's grants.
- New `tool/policy/approval_tests.rs`; `mod approval;` in `policy/mod.rs`; ownership records in `architecture/policy-guard-ownership.json`.

Tests:
- `scripts/dev_cargo.sh test --locked -p jcode-app-core --lib tool::policy::approval`: 4 passed, 0 failed (old plan card cannot approve new plan; policy change invalidates pending approval; approval issues exactly the scoped grants and the guard admits the call once; cancel revokes grants).
- `scripts/dev_cargo.sh test --locked -p jcode-app-core --lib tool::policy`: 30 passed, 0 failed.
- Tests use a temp JCODE_HOME under `storage::lock_test_env()` with `HookEnv::install`.

Limits:
- Approval state is in-memory; a restart drops pending/executing state (issued session grants persist in the store until revoked or expired).
- No TUI/CLI/protocol wiring (phase 10); no production caller of `propose`/`approve` yet.
- Root must regenerate the inventory ledger for `approval.rs` and `approval_tests.rs`.

## P03-04 sandbox (2026-12-01)

What changed:
- New `tool/policy/sandbox.rs` (+ `sandbox_tests.rs`). Two modes. **Off** (default) builds exactly `bash`, as before, and adds no metadata. **Required** applies when the session has access roots (`roots_revision > 0`) or the daemon runs with `JCODE_SANDBOX` set to anything other than empty or `off` (a typo fails closed to Required). There is no best-effort mode.
- Under Required, `prepare` runs the backend probe once per process (`OnceLock`, one log line) and fails with `sandbox_required_unavailable: <reason>` before any spawn. Then it collects canonical writable directories: the working dir (or the daemon cwd), the session's write roots, the tool scratch dir (`TMPDIR`/`JCODE_SCRATCH_DIR`), `/dev`, and on macOS the per-user temp dir (`confstr(_CS_DARWIN_USER_TEMP_DIR)`).
- macOS backend: `/usr/bin/sandbox-exec -p <profile> bash …`. The probe runs a real `sandbox-exec … /usr/bin/true`, so a daemon that cannot apply a nested profile is detected. `sandbox-exec` execs bash with the same PID, so process-group kill and timeout promotion are unchanged. Profile, with each path canonicalized and `\` and `"` escaped:
  ```
  (version 1)
  (allow default)
  (deny file-write*)
  (allow file-write* (subpath "<dir>") ...)
  ```
- Linux backend: a Landlock ruleset built in the parent that handles write-class access (WRITE_FILE, REMOVE_*, MAKE_*, REFER, TRUNCATE; ABI >= 3), with `PR_SET_NO_NEW_PRIVS` and `landlock_restrict_self` in `pre_exec`. The code is compiled and type-checked for `aarch64-unknown-linux-gnu`, but it has not run on a Linux host. Until it does, the probe returns `backend not qualified`, so Required fails closed on Linux. Windows and other platforms return `no qualified Windows backend` or `no qualified backend for this platform`.
- `tool/bash.rs`: `prepare` runs in `execute` before background dispatch, before the cargo wrapper and before the browser session helper. Under Required the browser helper is skipped, because it spawns outside the sandbox. The plan reaches all three spawn paths: foreground `build_contained_shell_command`, background (the same builder inside the task closure) and reload-detached `build_detached_shell_wrapper`. Under Required, ToolOutput metadata gets `sandbox: {backend, filesystem_write: "contained", filesystem_read: "not_contained", network: "not_contained"}`.
- `execution_guard.rs` under Required: `write`/`edit` must name a `file_path` that resolves (symlinks included) inside the working dir or a write root, even when the session has no roots. These tools are refused with `sandbox_required_uncontained`: apply_patch, lsp, open, macos_computer_use, browser, mcp, mcp_call, `mcp__*`, swarm, codemode, `schedule*`, selfdev, desktop_selfdev, debug_socket, and custom SDK callbacks. `ensure_provider_execution_supported` now rejects provider-owned tools whenever Required holds, including through the env var.

Empirical notes (macOS 26, `/bin/bash` 3.2): heredocs need a writable `TMPDIR`. Without one they fail with "cannot create temp file for here document", and the scratch dir covers this. `mktemp` ignores `TMPDIR` and writes to the per-user temp dir (`/var/folders/…/T`), so that directory is allowed. `/tmp` is not allowed. Herestrings, `$(…)`, `/dev/null` and nested `bash -c` behave normally, and nested shells stay contained.

Not contained: filesystem reads, the network, hooks (transform/pre_tool/post_tool subprocesses), the user `!` shell, host subprocesses outside tools, `skill_manage`/`memory` writes into the Jcode home (in-process tools outside the refused list), and the remote execution worker. The worker runs `BashTool::execute` in another process that does not hold the session's roots, so only `JCODE_SANDBOX` in the worker's environment makes it Required there.

Known risks:
- Apple has deprecated `sandbox-exec` and SBPL. It still ships and works on macOS 26, but a future release may remove it, in which case the probe fails closed.
- `(allow default)` leaves IPC open, so a contained shell can ask another process to write for it. Verified: `defaults write` succeeds through cfprefsd. `osascript`, `open` and launchd jobs are similar routes. Only the shell's own filesystem writes are contained.
- A linked git worktree keeps its `.git` data in the main checkout, outside the working dir, so `git commit` fails under Required until that path is added as a write root. Caches outside the boundary (`~/.cargo`, `~/.npm`) are also read-only, so fetches fail.
- The probe result is cached for the daemon's lifetime, so a later change in sandbox availability needs a daemon restart.

Tests (`scripts/dev_cargo.sh test --locked -p jcode-app-core --lib …`):
- `tool::policy`: 40 passed, 0 failed (10 new sandbox tests: env mode parsing, Off is plain bash with no metadata, SBPL escaping, write tools confined without roots including through a symlink, refused tools, fail closed with no child process in foreground or background, foreground/background/detached containment including nested `bash -c`, and a working dir containing `"` and `\`).
- `tool::bash -- --test-threads=1`: 61 passed, 0 failed.

Root must add ownership records for `sandbox.rs` and `sandbox_tests.rs`, update the outbound edges for `bash.rs`, `policy/mod.rs` and `execution_guard.rs` (each gains `tool/policy/sandbox.rs`), and regenerate the inventory ledger.
