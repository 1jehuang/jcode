# Session clone preservation

Purpose: implement real02 exact child configuration inheritance in existing local fork, daemon split and summary handoff consumers. No persistence fields or reset architecture are added.

Inbound tree:

```text
local commands dispatch
  launch_forked_session_local
    clone_session_for_prompt
      Session::clone_for_fork
connected Split
  client_actions::handle_split
    clone_split_session_with_feedback
      Session::load, same-ID live fallback only on NotFound
      Session::clone_for_fork
connected transfer
  client_actions::handle_transfer
    transfer_active_messages
    build_transfer_compaction_state
    create_transfer_child_session
      Session::create_handoff_child
```

Outbound tree:

```text
clone_for_fork
  create_handoff_child
    Session::create
    inherit_child_configuration
      current_agent_model_overrides -> existing worker sidecar read
  replace_messages
  append_fork_notice
consumer
  Session::save
  transfer only: save copied todos with source waits removed
  daemon only: inherit_session_env
  local only: stage startup submission and spawn terminal
```

## Cohesive extraction assessment

Read the full affected `session.rs`, `commands_review.rs` and `session_transfer_snapshot.rs`, plan 02 and session/provider research. Followed local terminal launch, daemon try-lock snapshot selection, transfer summary construction, existing worker sidecar read/write and account inheritance. `session.rs` already owns Session creation and fresh persistence/cache defaults. A focused `session/clone_policy.rs` inherent implementation keeps field inheritance beside those types without moving provider construction, storage, UI or daemon task ownership into another layer. Root adds only `mod clone_policy;`. `agent_models.rs` exposes its existing latest-sidecar lookup internally, shared with effective model selection, to preserve explicit clears without duplicating paths.

The policy copies system prompt and selected profile, working directory, model/provider/API method, reasoning effort, context cap, account pins and failover toggle, subagent model and worker overrides, improve mode, automatic review/judge toggles, debug/canary and testing-build metadata. Fork retains typed stored message contents and IDs plus compaction, then adds one hidden fresh-work notice. Handoff retains only supplied generated compaction and starts with no messages.

Fresh child ID/name/time and parent provenance come from Session::create. Provider conversation ID, usage turn ID, account failover-home history, original directory travel history, migration epoch, source title/bookmark, source presence, environment snapshots, memory injections, replay events and caches retain fresh-constructor defaults. Source runtime owns pending work. No service-tier or transport field exists in Session, so neither is invented.

Local fork uses live `app.session`, not a disk reload. Its adapter overlays provider effort because local `/effort` changes the provider before Session persistence, and uses active review/judge toggles. Daemon fork deliberately uses saved snapshot plus journal while the source is busy, with only missing same-ID snapshots permitting live fallback. Feedback model selection remains after inheritance. Transfer still saves child then todos, so failure of the second save may leave a durable child. Terminal launch failure can also leave a durable fork. This change does not invent atomic receipts.

## Validation

Dedicated state tests exercise shared fork/handoff constructors after save/load, fresh runtime boundaries, immutable source and copy-on-write compaction isolation, and latest worker sidecar changes including explicit clear. Dedicated local test calls the actual private clone helper with live provider effort differing from saved effort. Dedicated daemon test calls both actual snapshot/transfer helpers and verifies saved snapshot wins over unsaved effort/context changes.

All tests use tempdir-backed JCODE_HOME under the shared environment lock and restore it after panic. No provider completions or normal-home synthetic sessions are used. TempDir removes fixture data. Initial compilation encountered concurrent provider/catalog, gateway and config test wiring errors outside this lane, and a SharedContent test assertion was corrected to semantic JSON comparison.

Current default-feature base test build passed. Executable `target/debug/deps/jcode_base-95e16af3897dd468` ran all three clone-policy tests successfully. Consolidated cross-lane checks passed config 23, hooks 38, MCP client 8 and gateway 32 tests. Catalog scope had four passes and one unrelated macOS system-configuration NULL-object panic. The `catalog_subscription` filter matched zero tests because its file is included into the parent test namespace. Dedicated actual consumer tests passed after the root fixed the macOS proxy dependency: daemon split/handoff 1/1 and local fork with differing live effort 1/1. Current TUI executable `target/debug/deps/jcode_tui-e1be96744a3be6eb` also passed known-slash-command boundaries 6, embedded command behavior 3, prefix literals 1 and Unicode parser 1.

## Transactional metadata follow-up

Full affected `agent/provider.rs` and `commands.rs` were read before narrowing edits to bookmark/rename adapters. The provider file mixes route selection, account restore, effort and metadata controls. The command file owns many unrelated families. Only metadata mutation/persistence is extracted to `session/metadata.rs`; existing provider controls and command parsing stay in place. New dedicated tests remain separate from those large files.

Inbound tree is local save/unsave/rename and server client_actions metadata handlers, through Agent receipt helpers where applicable, to `Session::{set_saved_persisted,rename_title_persisted}`. Outbound tree is the existing small metadata mutations, optional unsaved environment snapshot, and Session save/journal/checkpoint storage. No transcript is cloned. Precommit failure restores metadata, environment snapshots and persistence/cache bookkeeping. Agent rename previously called log_env_snapshot, which could save best-effort before its explicit save. It now builds an unsaved snapshot and includes it in the single transaction.

Commit inspection covered save_inner, checkpoint_snapshot, write_json_fast and append_json_line_fast. Snapshot persistence returns success after atomic rename. Journal append returns success after write_all and resets last_meta before optional checkpoint. Fast writes have no fsync/power-loss guarantee. A later checkpoint error must retain the accepted metadata and return CommittedWithMaintenanceWarning. Legacy Agent wrappers log that warning, receipt helpers preserve it for server notification, and local adapters show applied-with-maintenance-warning text. Precommit errors retain the previous visible state and avoid success effects.

The three shared metadata tests passed against the current default-feature base executable, including persisted planning legacy/default/loaders. Root's actual app-core metadata filter passed39 tests, including Agent rollback/retry and daemon committed-maintenance-warning delivery. The daemon fixture observes Notification, SessionRenamed and Done without Error, then reloads the accepted title. Root also reran the actual TUI local metadata failure and local live-effort fork tests, one pass each. No optional checkpoint failure is misreported as a rejected committed mutation.
