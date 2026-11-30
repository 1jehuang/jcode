# Harmonization implementation state

User authorized the complete 13-phase production plan with parallel implementation. Baseline `5116320c9bda4ddba6cb77b6bceaac1e448781e8`, current first-wave HEAD `44a227799b` on `master`. This ledger records implementation, not production completion. Read it after compaction, then recheck Git, tasks and workers live.

## Current work and ownership

Only root stages, commits and pushes. Work in the shared checkout without branches/worktrees. Preserve unrelated work. All known first-wave new Rust sources are staged so architecture inventory sees their closure. Generated architecture reports are untracked evidence, not source deliverables.

| Lane | Active worker | Exclusive writes |
| --- | --- | --- |
| Architecture | `session_bat_1796046063149_c31e25d226836ab8` | architecture reviewed JSON, scripts/architecture and tests, source headers only after exact path coordination |
| Policy | `session_bug_1796046076826_7c3cabdcbf14038a` | tool/policy, narrow tool/mod.rs, agent/planning, backend_planning, narrow MCP management callers in agent/turn_execution, server/runtime_commands and tool/tests |
| Workflow boundaries | `session_chick_1796046205547_66331191e8cbe7ca` | ambient/delivery, persistence, new delivery_types, narrow ambient.rs registration |
| Completion boundaries | `session_chipmunk_1796046213974_dc7946a229fc95c2` | state_ui_input_helpers and completion modules |
| Root | coordinator | integration, Cargo queue, workflows, shared exports, gateway/hooks fixes, canonical state, scoped commits/push |

Earlier workers lost during reload. Their source persists and is being qualified by root. No task-owned Cargo process is active. Architecture reports remain generated evidence, not release closure. Other workers must not run Cargo, stage, commit or spawn workers.

## Binding constraints

- New/touched code has concrete purpose/invariants and actual outbound file tree. Reusable code also documents inbound consumers. Full-read and cohesive extraction evidence is required above 500 physical lines. Never hide true effect cycles as declaration edges.
- Preserve existing command semantics. Final all-client cutover is phase10. Native catalog entries explicitly remain migration-pending, not invented typed handlers.
- Credentials, profiles and personal provider registrations stay out of tracked sources. Synthetic sessions require dedicated JCODE_HOME, socket and JCODE_TEST_SESSION=1.
- Do not restart shared daemon or change active launcher during isolated development checks.
- Use configured Git identity and required pre-push Gitleaks hook. Never force-push or bypass secrets.
- T3 delegation tools search still returns no tools and terminal bridge env is absent. Native same-provider swarm is available. All workers use shared checkout.

## Current verified results

Root reran against current sources on 2026-11-30:

- `cargo check -p jcode-app-core -p jcode-tui`: pass.
- Base gateway: 33 passed, including real WebSocket revocation, token rotation, restart, admission/wait race and held OS lock. Root subsequently moved the sole atomic snapshot writer into `DeviceRegistry::persist_at` to remove authority/registry cycle, rerun needed.
- Protocol full suite: 136 passed, 1 ignored, no filtered tests. Extracted public facade and typed planning request included. Unused facade imports removed after this run, rerun needed.
- Architecture tooling: 21 passed before bat's additional Rust attribute/shebang regression. Bat reports 22 tests now, strict current-registered-source self-test still reveals closure errors.
- Base artifacts: 13 passed, real filesystem CAS race, ownership/auth/receipt denial, corruption and safe transfer plus legacy panel/applet migration adapters. Local AL only, no hosting claim.
- Actual app-core ambient: 70 passed including process fixtures. True delivery/persistence cycle now being removed by chick, rerun needed after source stable.
- Policy initial fixtures: 3 passed. Bug is finishing typed MCP management and stronger post-hook/SDK/nested dispatch/remote-ack regressions.
- Actual app-core metadata filter: 39 passed, including runtime rollback and daemon committed-warning Notification + SessionRenamed + Done with no Error and accepted reload.
- TUI completion contract boundaries: 3 passed. Chipmunk removing facade backedges, rerun needed after stable.
- Base config: 154 passed including actual child-process contention, raw model table/comment preservation and migration locking. Whole-snapshot save remains explicit replacement compatibility.
- Hook filter: 39 passed, 1 failed. Failure is argv fixture reading missing output under parallel env-derived timeout mutation. Root gave this literal-argv fixture an explicit 10s timeout instead of borrowing another test's temporary 100ms config. Needs rerun. Hook/MCP/capability filters after this failure did not run.
- Actionlint on both changed workflows and all 8 CI guard tests: pass.

Resumption validation on 2026-11-30:

- `PYTHONPATH=. python3 scripts/test_architecture.py`: 22 passed.
- Hook filter: 38 passed.
- Native provider context, transport, and catalog filters: pass.
- Provider catalog filters: Anthropic 14 passed and OpenAI 8 passed after converting fixtures to endpoint/account-scoped metadata.
- Policy fixtures: 8 passed, including typed MCP management, transformed input, awaited revocation, nested batch, SDK ceiling, and planning checks. The deferred MCP SDK fixture now explicitly includes the fixed surface in its base ceiling.
- TUI planning, completion, metadata, and clone regressions: all exact named tests passed.
- ACP control, edge, dispatch, and turn-envelope suites: 11 passed.
- App-core metadata and session clone regressions: 3 passed.
- Protocol full library suite: pass.
- `cargo check --locked -p jcode-app-core -p jcode-tui`: pass.
- Full `jcode-base` library run reached 2,839 passed and 7 failures. The failures are unrelated environment-sensitive AppleScript, macOS power assertion, and usage-cache tests; the changed scoped hydration failure was fixed and its exact regression passes. Full app-core was stopped after unrelated long-running SDK/todo tests exceeded the validation budget.

Test tasks: `94813585nk` gateway/protocol/Python pass, `028486xwlp` artifact/ambient/policy/metadata/completion pass, `140308botf` config pass then hook failure. `91327662nt` shared check pass. Never count zero selected tests as acceptance.

## Integration work next

1. Bat registers reviewed first-wave fragments and missing real ownership. Last scoped report had203 findings before header remediation. Full repository still has thousands of legacy findings and is not release-ready.
2. Root gateway data writer cycle fix is source-stable. Bat update gateway edges/headers. Root hook fixture/test-import fixes source-stable. Bat render/hash headers, then release base Cargo.
3. Chick removes actual delivery/persistence data/service cycle. Chipmunk removes completion routing backedges without duplicate state or behavior. Bug removes generic internal dispatch bypass and adds real entry-to-effect regressions. Coordinate headers with bat.
4. Rerun base config/hooks/MCP/catalog, native provider transport/context, protocol, ACP43 real library route tests, TUI metadata/clone/completion and stronger policy/ambient suites after source stable.
5. Make scoped validated commits using configured identity, scan outgoing commits and push. GitHub DNS still fails on current `git ls-remote origin HEAD`, so fetch/push remains externally blocked. Existing only implementation commit `069135b795` is local.

CI bounded extraction review is in implementation/ci.md. Root authorized exact current hash, expiry2026-12-07, max1000 lines, with earlier trigger on release authorization, check names, platform feature/job changes. No blanket exemption. All other oversized source decisions need real reviewed evidence.

## Still open

M0 repository/companion ownership and M1 strict full architecture closure. K1/K2 foundations exist, not full typed command dispatch. Remaining session lifecycle/transcript/context, durable grants and immutable approvals, actual sandbox, extension/import runtime, complete provider controls, hosted artifacts/accounts/continuation/companions, convergence09, all-client transactional migration10, full acceptance11 and deployed rollout12 remain open. Do not report complete after first-wave tests.
