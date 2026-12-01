# Harmonization implementation state

User renewed authorization on 2026-11-30 to finish the complete 13-phase production plan with parallel implementation. Current starting HEAD is `ebc6d60a6088fe79f4ba8734d1280951d09d2884` on `master`. This ledger records implementation, not production completion. Read it after compaction, then recheck Git, tasks and workers live.

## Current work and ownership

Only root stages, commits and pushes. All workers share this checkout. Preserve unrelated work. Root serializes Cargo, shared exports/protocol, manifests, architecture metadata and integration. Completed bounded contract slices are recorded below and are not runtime qualification.

| Integrated slice | Commit | Evidence and limit |
| --- | --- | --- |
| K2 command catalog, typed DTOs, operation recovery | `be5501ff4c` | Protocol command tests passed; no universal client dispatch or durable executor |
| P2 policy grants and admission | `be5501ff4c` | App-core policy tests passed; in-memory ceilings only, no persisted approval or OS sandbox |
| S2 transcript snapshot | `be5501ff4c` | Base transcript tests passed; no transactional lifecycle/context/checkpoint service |
| S1 session ports | replacement pending validation | Prior file-tree CAS placeholder replaced by owning-host session references, detached snapshot metadata, transition/delivery receipts and context/summary DTOs. No durable owner or persistence adapter |
| E2 inert import staging | `be5501ff4c` | Import staging tests passed; captured Skill preparation adapter now pending validation, no activation, trust commit or execution |
| W1 workflow ports | `0ca5b7eb58` | Workflow crate tests passed; no executor, timer, persistence or delivery |
| A1 artifact ports | `40ae36f0f1` | Artifact port test passed; no ACL enforcement, hosted storage or publication |
| C1 connection services | `40ae36f0f1` | Four protocol service tests passed; no credential resolver, hosted adapter or companion consumer |
| U1 provider ports | `e93bbd45c1` | Three provider fixture tests passed; no provider/account runtime or live API |
| Daemon session metadata | `51d4dc47a2` | 3 real-socket and 5 service tests; same-UID peer check, Windows disabled, `durable: false` receipts |
| P2 guard, S2 lookup/export, E2 activation runtime, WD/WR worker store, M0 ledger | `9bb0070f24` | 33 app-core, 5 extension, 17 workflow-store and 5 socket tests passed; 25 architecture tests. Not wired to clients. Three app-core tests from `ebc6d60a60` fail (2 Agent-drop policy, 1 SDK nested callback) and the SDK test group hangs |
| U2 truthful account removal and pending login | `ba3050323c` | 7 isolated credential-store tests; provider token revocation reported Unsupported, never claimed |
| WR ambient workflow mirror | `b99ddf8b88` | 5 mirror tests plus ambient suite; queue stays authoritative, store errors logged, outbox receipt only logged |
| E2 native SkillRegistry adapter and vendor tool names | `c33d341242` | 7 extension_runtime tests; no app-core caller feeds `add_registry` yet |
| U2 truthful maintainer feedback outcomes | `88f26ae4f5` | 8 report tests; TUI `/feedback` still on the old path; no sender returns a receipt |
| P2 durable grants in admission, fixed policy/agent/SDK tests | `3798eac8ea` | Grant, SDK and policy tests pass; nothing in production issues grants yet |
| S2 typed compaction and request budget | `19179f9f47` | 5 compaction tests; TUI `/compact` still on the old path |
| Ambient queue lock retry | `375c1beaeb` | Ambient + compaction run 8 of 8 green after the fix, 4 of 8 failing before |

Wave-2 validation (2026-12-01): full `jcode-app-core --lib` ran 2519 passed, 5 failed, 43 ignored. Four failures pass alone (cross-test env interference: `explicit_model_and_effort_on_empty_session_survive_reload_resume`, `resume_all_does_not_bypass_pending_usage_limit_reset`, `busy_agent_checkpoint_never_waits_and_idle_index_stays_reserved`, `transformed_inspection_cannot_become_memory_mutation`). `system_prompt_socket_creation_attach_resume_fork_and_no_leaking` fails alone with "still has a runtime owner" from `server/session_manager.rs`, outside every harmonization lane; baseline check at `ba3050323c` pending. Architecture unit tests 25 pass; repository-wide M1 debt is 3059 header, 3088 record and 817 extraction items.

| Lane (wave 3, spawned 2026-12-01) | Worker | Exclusive scope |
| --- | --- | --- |
| P03-03 plan approval | `session_guppy_1796115403211_404b3e126de54987` | `tool/policy/approval.rs` and tests; plan version/digest lifecycle; first production caller of `GrantStore::issue`; no client wiring |
| P03-05 access roots | `session_hatchling_1796115427176_ff1c9afe83343a0f` | `tool/policy/roots.rs` and tests; staged/committed directory transition with identity recheck; opt-in guard hook |
| E2 partial publication and native refresh | `session_calf_1796115438477_97d38aa7333aac18` | `jcode-base/src/extension_runtime/`; per-contribution blocking; last-good native generation |
| Root | `kitten` | Manifests, ledger, extraction decisions, shared exports, Cargo queue, commits |

Wave 3 integrated on `origin/master` `5d330e295`: E2 partial publication `344b07f40`, P03-03 approval and P03-05 roots `2a9211f6e`, then provider-owned tools refused while a session has roots. `tool::bash` + `tool::policy` 91 of 91 pass single-threaded; two bash failures seen in a parallel run (`bash_executes_with_null_optional_arguments`, `indirect_dispatch_paths_cannot_bypass_the_gate`) are `HOME` env interference, not code faults. Wave-3 workers ended with the daemon disconnect.

All wave-2 workers finished and were stopped. Held back from wave 3: TUI `/feedback` and `/compact` routing (`jcode-tui/src/tui/app/commands.rs`, 3658 lines without header or exception) and the app-core skill-refresh caller (`agent.rs`, `skill.rs`, also ungoverned large files). Both are phase-10 client adoption and need a full-inspection extraction decision first. P03-04 real sandbox backends and M1 strict closure remain open.

| Lane (wave 4, spawned 2026-12-01 from Claude Code root) | Exclusive scope |
| --- | --- |
| TUI `/feedback` adoption | New `jcode-tui/src/tui/app/commands_feedback.rs`, feedback handler out of `commands.rs` plus its header, `tool/feedback/report.rs` wording, `pub mod feedback` |
| Shadow skill generation | New `tool/skill_generation.rs`; `agent/prompting.rs` snapshot reports `generation { revision, blocked }`; global registry only; not authoritative |
| P03-04 sandbox | New `tool/policy/sandbox.rs`; write-only containment; macOS `sandbox-exec`, Linux Landlock unqualified until run on Linux; `Off` default, `Required` fails closed |
| Architecture ratchet | `scripts/architecture` `--ratchet`, CI workflow, pre-push hook, README |

Decisions (taken by a Fable 5.2 decision agent, 2026-12-01): `/compact` is not routed yet. The typed service drops the "Cannot compact" reason and history count, and threshold and focus are Unsupported, so it would be a regression. It moves to `Agent::request_manual_compaction` once the outcome carries the reason. Repository-wide header closure is relabelled M2, not M1: M1 (checks pass on fixtures) is done. The debt is replaced by a no-new-debt ratchet. An owner decision is pending on amending rule 00 to give upstream-origin files a cohort policy.

Workers may inspect/edit but must not run Cargo, stage, commit, push or spawn workers without root authorization. Root must await all workers before handback.

## Binding constraints

- Preserve the complete plan in `harmonizationplan/README.md` and its 40-milestone dependency graph. Foundations are not completed production milestones.
- Purpose/invariants plus actual outbound file trees are mandatory for changed code. Reusable modules include inbound trees. Files over 500 lines require cohesive extraction or an exact reviewed exception, never arbitrary splitting or fabricated dependency edges.
- Preserve existing command semantics until phase10 all-client adoption. Native entries remain migration-pending until actual domain bindings exist.
- Credentials and personal provider registrations stay out of tracked files. Synthetic sessions require dedicated JCODE_HOME, unique socket and JCODE_TEST_SESSION=1. Do not restart the user's shared daemon or change launcher during isolated checks.
- Use configured Git identity. Scan outgoing commits with Gitleaks and retain the pre-push hook. Never force-push or merge unrelated branches merely to clear divergence.
- T3 orchestration discovery on 2026-12-01 returned no tools and terminal bridge env is absent. Native same-provider swarm is available. Active root scopes remain architecture metadata, shared exports/manifests, validation and commits.

## Repository integration

At 2026-12-01 resumption the checkout contained interrupted protocol service ownership edits. After fetch, `master` is 478 commits ahead and 465 behind `origin/master`, with multiple merge bases. `origin` is `https://github.com/SiavZ/jcode.git`, `upstream` is `https://github.com/1jehuang/jcode.git`. `git ls-remote origin HEAD` now succeeds and reports `af86361929287b48c2a2b199885ec201ba886b11`. Remote reachability is restored. Safe publication still requires handling branch divergence without force or unrelated integration.

## Prior validated work

Commit `ebc6d60a60` completed first-wave boundaries after earlier scoped commits. Previous validation reported architecture 22 tests, hooks 38, native provider transport/context/catalog tests, Anthropic 14 and OpenAI 8 catalog tests, policy 8 tests, TUI planning/completion/metadata/clone tests, ACP 11 tests, app-core metadata/clone tests, protocol library suite and locked app-core/TUI cargo check passing.

The full base suite reported 2,839 passes and 7 unrelated environment-sensitive AppleScript, macOS power assertion and usage-cache failures. Full app-core was stopped after unrelated long-running SDK/todo tests exceeded the prior validation budget. Those results predate resumed changes and cannot qualify this new work.

## Current implementation and validation queue

1. Root integrates completed bounded contract slices and keeps their limitations explicit.
2. Validate replacement S1 contracts and captured Skill invocation adapter. Source files and reviewed ownership are integrated in the working tree. `cargo test --locked -p jcode-protocol --lib` passed 145 tests, 1 ignored, on 2026-12-01.
3. On 2026-12-01, root moved the implementation to the standalone `crates/jcode-workflow-store/` crate. Its real-file SQLite transactions, fencing, event/outbox and effect recovery passed 10 focused tests; this remains storage infrastructure, not a running workflow executor or production runtime.
4. S1 session ports passed 10 focused contract tests. Captured Skill preparation passed 6 app-core extension port tests. The standalone workflow store passed 10 tests. Typed bookmark/title command service passed 5 isolated storage tests. These are bounded implementations and remain separate from daemon authorization, dispatch, native promotion, client migration and end-to-end production acceptance. The plan-link validator checked 1,274 local links with no errors or warnings; architecture tests passed 22 cases after header and ownership corrections.
5. Commit scoped milestones, run the configured secret scan, and attempt publication only after handling branch divergence safely.
6. Continue remaining plan milestones and complete real acceptance before any production completion claim.

## Still open

M0 repository/companion ownership and M1 strict full architecture closure. K1/K2 foundations exist but are not full typed command dispatch. The integrated W1/A1/C1/U1 slices are provisional contracts, not their production runtimes. Remaining session lifecycle/transcript/context, durable grants and immutable approvals, actual sandbox, extension activation/import runtime, durable workflow execution, hosted artifacts/accounts/continuation/companions, complete provider controls, convergence09, all-client transactional migration10, full acceptance11 and deployed rollout12 remain open. Cross-repository/hosted deployment requires actual implementations and deployment evidence. Do not report complete after a subset of tests or contract commits.
