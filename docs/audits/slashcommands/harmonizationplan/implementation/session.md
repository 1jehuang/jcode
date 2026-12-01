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

## Session lookup and transcript export services (S2 tasks 4 and 5, bounded)

Built in `crates/jcode-app-core/src/session_commands/`:

- `lookup.rs`: `lookup_session(query)` resolves an exact valid session ID first, otherwise an exact match on `sanitize_title(display_title)`. Duplicate titles return `Ambiguous` with every candidate (newest first) and never pick one. `sanitize_title` is idempotent: controls and invisible bidi/format characters become spaces, whitespace collapses, ends trim, other Unicode (including emoji ZWJ sequences) and case are preserved. Lookup is read-only: sessions with a pending rewind marker are skipped rather than loaded, because every loader would complete that recovery with a write. Unreadable or skipped snapshots are counted in `skipped`, so a caller can see that a "unique" match came from an incomplete scan.
- `export.rs`: `ExportSnapshot::capture` copies rows from the shared `render_messages_and_images_with_compacted_history` renderer with all compacted history visible, drops the renderer's UI lazy-window notice, records `compacted_count` and redacts secrets. `render` emits Markdown or plain text with explicit compaction provenance and an end-of-compacted-history marker. It keeps message text and code fences verbatim, puts tool results inside a fence longer than any backtick run they contain, normalizes CRLF and replaces other control characters with U+FFFD. Stored data is never mutated. `LatestReply(n)` uses `/copy N` semantics (1 is the latest). It counts distinct rendered assistant replies, so tool-only assistant messages and tool result rows are excluded. A test checks it against `TranscriptSnapshot::from_session(AssistantReply)`.
- `destination.rs`: `write_create_new(root, name, bytes)` accepts only one plain name component. It writes and fsyncs a uniquely named `create_new` partial file (mode 0600), then publishes it with `hard_link`. That call never replaces an existing entry and never follows a planted symlink, so the destination either does not exist or holds the complete content. Partial files are always removed. The root must be a real directory, not a symlink.
- `services.rs`: internal descriptors `jcode.session.lookup` (read-only, host target, `session.lookup.read`) and `jcode.session.transcript.export` (external effect, session target, `session.transcript.export`, optional `format`, `reply`, `file_name`). Admission is shared with the metadata pattern: a closed descriptor set, a trusted scope and caller, `validate_invocation` against capabilities from the trusted context, an optional `expected_revision` checked against `transcript_revision`, and idempotency reported as unsupported. `prepare_export` captures under the caller's lock; `commit_export` renders and writes after the lock is released. Export receipts carry the transcript revision and `durable: false`. An existing destination returns `Conflict` with no overwrite. Raw filesystem errors are never returned.

The daemon bridge `server/session_metadata.rs` now also handles the RuntimeCommands `session_lookup_invoke` and `session_export_invoke`. Their preconditions match metadata: a same-UID peer, Subscribe, and a check that connection, registry and Agent are still bound together. Lookup runs on a blocking thread without taking the Agent lock. Export snapshots under a non-waiting Agent lock, releases all locks, then writes. The destination authority is the daemon-owned `$JCODE_HOME/exports`. A client chooses at most a single validated file name and cannot choose a root or path. Metadata inspect additionally returns `services.descriptors` and `services.transcript_revision`. The existing metadata, /save, /rename, resume, /transcript and legacy RuntimeCommand behavior is unchanged.

Limits: lookup parses every snapshot header on each call (no index). Matching is case-sensitive and does not apply Unicode normalization (NFC). A live session whose snapshot has never been persisted cannot be found. Exported reasoning follows the renderer's `reasoning_display` config. Tool inputs are not exported. Only the final root path component is checked for symlinks; ancestor swaps need an openat-based policy (track 03). Link-based publication requires a filesystem with hard links. No client (TUI/CLI/ACP/SSH/Desktop), clipboard delivery or rewound-range fixture is migrated or covered. This is not production-ready.

Validation (2026-12-01): `scripts/dev_cargo.sh test --locked -p jcode-app-core --lib session_commands::` ran 15 tests: 14 passed and `export_redacts_secrets` failed because its fixture did not match a redaction pattern. After the fixture was fixed, `scripts/dev_cargo.sh test --locked -p jcode-app-core --lib session_` passed all 15 `session_commands::` tests (10 new, 5 existing metadata), the 3 existing `session_metadata` socket tests and the 2 new `session_services` socket tests. The same filter had 6 failures in other lanes' areas, none in these files: 2 Agent drop/session tool policy tests and 4 bash session-environment tests ("could not load saved cloud environment"). Header checks report no header errors for these files. The remaining scope errors are "requested path is not tracked" for the new untracked files, stale inventory ledger rows, and the extraction line bound on `client_lifecycle_tests.rs` (2 added mod lines). Root resolves these by staging the files and regenerating the ledger.

## Compaction and request-budget service (S2 task 6, bounded)

New file `crates/jcode-app-core/src/session_commands/compaction.rs` (tests in `compaction_tests.rs` next to it). It wraps the existing `CompactionManager` and does not change it.

- Descriptor `jcode.session.context.compact` (internal, mutation, session target, capability `session.context.compact`). It uses the same admission as lookup and export: `services.rs` `admit` now also searches `compaction_descriptors()`.
- Grammar. `mode`, `threshold` and `focus` are three separate typed arguments, and only one may be given. The legacy text form `parse_compact_text` accepts `` (run), `mode`, `mode status`, `mode <reactive|proactive|semantic>`, `threshold <value>` and `focus <text>`. Any other word is rejected and is never read as focus text. Threshold values are `NN%` (1 to 100), or `N`, `Nk` or `Nm` tokens.
- Budget. `ThresholdBudget::new(requested, context_limit)` keeps the requested value and computes an effective token count, clamped between 10% and 95% of the limit, with a `clamped` flag. `for_model(new_limit)` recomputes from the original request after a model change. `request_budget` reports the real numbers for the next request from `stats_with`: limit, effective and estimated tokens, usage, active and compacted messages, summary and in-flight state.
- Revision. `compaction_revision` covers the session ID, compacted count and provider model. After a model switch or an applied compaction, an invocation that carries the old `expected_revision` gets `Conflict`.
- Outcomes. A provider whose `supports_compaction()` is false gets `Unsupported` with `command.session.compact.provider_unsupported`. Focus text and threshold overrides also get `Unsupported` (`focus_unwired`, `threshold_unwired`), because summary generation has no focus input and the manager has no per-session threshold setter. A started run returns `Completed` with the pre-run budget and a non-durable `compaction.started` receipt. When the manager refuses to start (too few messages, usage too low, already running, unsafe cut), the result is `Rejected` with `not_applicable`, and raw reasons stay in the logs.
- Failed summary and retention come from the existing manager. A failed summary clears only the pending state and never advances `compacted_count`. The cut uses `safe_compaction_cutoff`, and the summary is placed first in the request. The system prompt is not part of the message list, so retention cannot reorder it.

Not changed: TUI `/compact`, `/compact mode` and automatic compaction still use the old path in `crates/jcode-tui/src/tui/app/commands.rs`, which is outside this lane. To route them through the service, replace the inline parsing there with `parse_compact_text` and the run branch with `execute_compact` (or call `force_compact_with` the same way), which is a root/track-10 edit. No daemon RuntimeCommand exposes the descriptor yet.

Update (focus routing): the grammar, outcome and "Not changed" notes above are superseded. Any `/compact` text not led by `mode` or `threshold` is now focus text (at most 2,000 characters), passed to summary generation as quoted user text for both native and text summaries. `execute_compact` takes the compaction lock itself (a held lock is `Rejected`/`Busy`), a refused run keeps its reason and budget in `CommandError.detail`, and success data carries the full status block. Local TUI `/compact` (`commands_compact.rs`), the daemon `Request::Compact { focus }` path (`Agent::request_manual_compaction`), `/fix` recovery and ACP `/compact [instructions]` all call the service. Threshold stays `Unsupported` and now says so.

Validation: `JCODE_TEST_SESSION=1 scripts/dev_cargo.sh test --locked -p jcode-app-core --lib session_commands` passed 20 of 20, including the 5 new tests. They cover threshold and grammar disjointness, recompute on model change with a stale-revision conflict, unsupported provider/focus/threshold outcomes, a failed summary that leaves the API request byte-identical, and a tool call/result pair across the cut (the cut moves from 20 to 19) with the summary first. Fake in-process providers are used, never the network. Summary-running tests use the shared isolated JCODE_HOME helper.
