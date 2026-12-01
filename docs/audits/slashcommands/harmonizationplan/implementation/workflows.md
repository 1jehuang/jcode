# actual05 scheduler durability

Owner lane: Make scheduled delivery recoverable. No subagents, commits, shared server/protocol, Cargo or lockfile edits.

## Exact paths

Actual queue is `crates/jcode-app-core/src/ambient/persistence.rs`, with `manager.rs` and `runner.rs`. There is no `crates/jcode-base/src/ambient*` in this checkout. Ownership includes these modules, `ambient.rs` registration, new `ambient/delivery.rs`, `ambient/delivery_tests.rs`, runner extraction helpers/tests, and `tool/ambient.rs` plus its cohesive extraction helpers. The compatibility `ambient_runner.rs` reexport is unchanged.

## Trace and contract

ScheduleTool create -> AmbientManager schedule -> ScheduledQueue stable-inode transaction -> atomic storage write. Previously runner take_ready_direct_items removed all due direct entries, then delivered each and merely logged failure. A crash between removal and delivery lost accepted work.

New delivery records flatten existing ScheduledItem fields into the existing JSON array and default absent delivery metadata to pending. Same-file transactions avoid a dual-file commit gap. Stable queue lock serializes all mutations and backup recovery reads. A separate stable per-item OS lock remains held throughout delivery. Process exit releases execution ownership. Recovery replaces a pre-admission claim token before execution. Ack/retry is conditional on that token. Cancellation persists a terminal record and invalidates claim polling. Preflight failures persist error and a 30-second retry delay. Delivered and cancelled receipts remain inspectable indefinitely pending a reviewed retention policy.

Before an effect starts the runner persists Delivering. Owner death or error after that boundary produces Uncertain and never automatically replays the effect. Only an explicit server rejection that a session is not live allows headless fallback. Ambiguous notification transport errors do not force another delivery. Uncertain receipts appear in actual schedule tool listing and debug queue JSON. Reconciliation and explicit retry authorization need the root-owned server/protocol idempotency contract. Dropping a cancelled delivery future cannot retract an already published notification or undo a tool effect.

Ambient-target queue entries currently feed the ambient context without dequeue. This patch first addresses the actual destructive direct-delivery path. Legacy pop APIs remain compatibility operations pending replacement of their public consumers.

## Inspection and extraction

Cohesive extraction completed in `ambient/runner_{cycle,delivery,projection}.rs` and `tool/ambient/{schedule,permission,channel}.rs`. Existing names reexported. Main runner 464 physical lines, tool facade 476 before generated architecture headers, all helpers and tests below 500. No effect behavior changes in permission/channel extractions. Architecture owner vole has reviewed purpose/invariant/dependency facts and approval to render headers once stable.

## Review followthrough

Root review closed four additional gaps. Live notification connect/send/read has one 30-second deadline. Timeout after admission leaves Uncertain. A Unix socket fixture returns Ack but never Done and checks the private deadline helper at 40ms. Queue transactions use immediate try_lock busy errors rather than blocking the async worker. A held-lock fixture verifies bounded failure without overwrite, and contention writers explicitly retry busy errors. Scheduled children use shared Session::clone_for_fork before title/model/cwd overrides, preserving effort, account pins and context caps. Actual ScheduleTool list filters created_by_session using ToolContext, with a two-owner privacy fixture.

Rollback to an old binary needs coordinated writer shutdown and a pending-only queue export, retaining the full journal backup. Old binary readers ignore delivery metadata and would otherwise see terminal rows as queued work. No live migration, rollback or deployment was performed.

Root owns final default-feature Cargo execution. Source stable again at 10:26:26, rustfmt and scoped git diff --check passed. Architecture owner has render approval. Whole actual05, recurrence, hosted schedules and external idempotency reconciliation remain beyond this first durability slice.

`cargo test -p jcode-app-core --lib ambient:: --no-default-features --no-run` passed before registering new durability tests.

Subsequent `cargo test -p jcode-app-core --lib ambient:: --no-default-features` blocked by concurrent shared edits: missing gateway/config.rs and gateway/http.rs, resolve_connect_host and GatewayConfig imports, and provider/models/model_catalog_state.rs cached model callback signature mismatch. Those files belong to other lanes and were not edited here.

Dedicated fixtures use tempfile paths. Process child exits without destructors to verify OS-lock recovery and repository context preservation. Fixtures cover retry persistence, duplicate claims, stale-token ack, owner cancellation, terminal receipts, priority order, concurrent stale queue writers, uncertain admission recovery and no automatic uncertain replay. Real runner fixtures exercise failed delivery requeue and live delivery through durable ack. Live server fixture uses isolated home, runtime, socket and JCODE_TEST_SESSION=1.

Root reran `cargo test --locked -p jcode-app-core --lib ambient::` on 2026-11-30 after the proxy dependency repair and coherent data-contract extraction. All 72 tests passed with zero failures. This includes the two exact legacy/tagged delivery wire fixtures, real process-exit recovery, live subscribed delivery, failed transport handling and actual tool ownership checks. `delivery_types.rs` now owns immutable serialized state below delivery and persistence, eliminating their effect cycle. The ambient-only session admission registry is a focused lower module with unchanged public reexports. Temporary fixtures clean themselves. No live migration or deployment occurred.

## WR workflow runtime (phase 05, on top of WD)

Scope: `crates/jcode-workflow-store/**` only. Not wired into app-core. The owned workspace/worktree service (W05-05 `workspaces.rs`) is deliberately left out of this lane.

What was built, in the store crate:

- `src/runtime.rs` (new). `register_worker` writes an idempotent durable worker row. `claim_next` claims the oldest runnable workflow (Ready, or Claimed/Running with an expired lease, never one with pending cancellation) and records the claiming worker. The claim carries a fresh token and an incremented generation. `heartbeat` extends a live lease, fenced by token rather than revision. After a cancellation request it durably moves the workflow to `Cancelling`: the request is observed, the worker stops, then `acknowledge_cancel` makes it terminal. `finish` commits the result, its outbox effect intents and the state event in one transaction. A reused effect id or idempotency key rolls back the whole result.
- `src/effects.rs`. `pending_outbox_effects` lists undispatched result-committed intents. `dispatch_outbox_effect` exposes each intent at most once per idempotency key, committing uncertainty first. Outcomes go through the existing idempotent `reconcile_effect`.
- `src/repository.rs`. Schema version 2 adds `workers`, `workflows.worker` and `effects.outbox`. A version 1 file migrates in the open transaction. Any other version is still refused. `cancel` now keeps the claim token, so the holding worker can observe the request. The `fence` cancellation check still blocks every claimed write. `acknowledge_cancel` accepts `CancelRequested` or `Cancelling`. `change` takes an optional expected revision, and the existing public methods still pass one.
- Tests: `src/runtime_tests.rs` (takeover and stale-fence rejection of heartbeat, result and effect, two concurrent claimer threads on separate connections, cancel before and after claim, cancel before and after completion, atomic result-with-effects and a two-thread single dispatch) and `src/recovery_tests.rs` (a simulated crash through `mem::forget` that leaves the WAL in place, then reopen: expired lease reclaim, the old holder rejected, the in-flight effect left for reconciliation rather than replay, the undispatched outbox kept, an exposed outbox effect not redispatched, completed results immutable, and the version 1 to 2 migration).

Validation, 2026-12-01:

- `TMPDIR=/private/tmp/wr-lane scripts/dev_cargo.sh test --locked -p jcode-workflow-store`: 17 passed, 0 failed (10 existing and 7 new). Six runs in total, all green.
- With the default macOS `TMPDIR` (`/var/folders/...`), all 17 fail with `SQLITE_CANTOPEN_SYMLINK` (1550). This predates this lane: `open` passes `SQLITE_OPEN_NOFOLLOW`, which rejects any symlinked path component, and `/var` is a symlink on macOS. Callers must pass a canonical path.
- `rustfmt --edition 2024` was run on the crate sources. Headers were rendered with `python3 -m scripts.architecture.render_headers --write`. `python3 -m scripts.architecture.check --only <each store file>`, run against a temporary index holding the untracked files, reports every header as `verified`. The only errors left are the stale or missing `architecture/inventory-ledger.json` rows for the changed and new files. That ledger is shared and regenerated by root (`--write-ledger`).

Limits: this is not production-ready. Each heartbeat bumps the revision and journals an event. `claim_next` scans one page (`MAX_PAGE`) of candidates through `json_extract` with no index. Nothing promises exactly-once external effects: a dispatched effect with no recorded outcome needs an admitted reconciler. A crashed worker's `CancelRequested` or `Cancelling` record waits for an operator `acknowledge_cancel`. There is no worker liveness or deregistration and no fairness, quotas or retry budgets. A rollback to a version 1 binary refuses the migrated file.

Next integration step (W05-03/W05-04): an app-core adapter, the proposed `crates/jcode-app-core/src/workflow/workers.rs`, should own one `WorkflowStore` per daemon. The ambient scheduler (`crates/jcode-app-core/src/ambient/runner.rs` with the `persistence.rs` `ScheduledQueue` claim/ack) is the first consumer. Each due scheduled item becomes a workflow. The runner loop calls `claim_next`, then `start`, `heartbeat` during delivery, and `finish` with the notification as an outbox intent. A separate dispatcher drains `pending_outbox_effects`, and `Uncertain` maps to `NeedsReconciliation`. Recurring triggers and the queue migration (W05-07) come after that.

WR status (2026-12-01): the first consumer exists. `crates/jcode-app-core/src/ambient/workflow_mirror.rs` (183 lines) owns one `WorkflowStore` per daemon. It is opened lazily by the ambient runner and kept in `AmbientRunnerInner`. The file sits at `<JCODE_HOME>/ambient/workflows.sqlite`, next to `queue.json`. The directory is canonicalized before the NOFOLLOW open, so symlinked parents such as macOS `/var` work. The runtime socket directory was not used, because on macOS it is `$TMPDIR` and does not survive a reboot.

It runs alongside `ScheduledQueue` and does not replace it. The queue still decides delivery. Its claim, `begin_delivery`, cancel polling and `finish_delivery` are unchanged. In `deliver_ready_direct_items`, after the queue admits a delivery, the runner creates workflow `ambient:<item id>` and claims it through `claim_next`, then starts it. During delivery it heartbeats on the existing 100 ms check, at most once a second with a 60 s lease. It finishes `Completed` with one outbox intent (`ambient.delivery_notification`, idempotency key = item id) or `Failed` with none. If the queue fences the delivery out, the runner cancels and acknowledges the workflow. An abandoned attempt (lease expired after a crash) is claimed on the next `begin` and closed as `Failed`; the queue marks the same item `Uncertain` and does not redeliver it. After each pass a dispatcher drains pending outbox intents with `dispatch_outbox_effect`, so each key is exposed once. A failed send is recorded as `NeedsReconciliation` and never resent. Workflow errors are logged and never block delivery.

Honest limits: the outbox notification is a delivery receipt that the dispatcher only logs. The real live-session or headless delivery still happens in the queue path, because `EffectIntent` has no payload and moving delivery into the outbox would change today's semantics. A workflow-level cancel does not stop queue delivery yet. Only items admitted by `begin_delivery` get a workflow. The ambient-cycle (non-direct) path is not mirrored. Recurring triggers and the queue migration (W05-07) remain open.

Tests: `TMPDIR=/private/tmp/wr-lane JCODE_TEST_SESSION=1 JCODE_HOME=/private/tmp/wr-lane/home scripts/dev_cargo.sh test --locked -p jcode-app-core --lib workflow_mirror` runs 8 tests, all passing. They cover restart with no resend, a failed send needing reconciliation, a failed delivery with no outbox, crash recovery with a stale-fence rejection, no double begin, cancel, a heartbeat that sees an external cancel, and a symlinked directory. The same command with filter `ambient` passed 82 + 4 tests.
