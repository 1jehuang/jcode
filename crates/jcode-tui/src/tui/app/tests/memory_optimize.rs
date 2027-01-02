#[test]
fn test_memory_optimize_idle_poll_fires_then_cooldown_blocks() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.memory_enabled = true;
        app.memory_optimize_enabled = Some(true);
        // Simulate a session idle past the default 1800s window.
        let now = std::time::Instant::now();
        app.app_started = now - std::time::Duration::from_secs(3600);
        let utc = chrono::Utc::now();
        assert!(app.poll_memory_optimize_at(now, utc, false));
        // Same wall-clock moment: the cooldown must block a second pass.
        assert!(!app.poll_memory_optimize_at(now, utc, false));
    });
}

#[test]
fn test_memory_optimize_session_override_off_blocks_poll() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.memory_enabled = true;
        app.memory_optimize_enabled = Some(false);
        assert!(!app.poll_memory_optimize_at(std::time::Instant::now(), chrono::Utc::now(), false));
    });
}

#[test]
fn test_memory_optimize_memory_feature_off_blocks_poll() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.memory_enabled = false;
        app.memory_optimize_enabled = Some(true);
        assert!(!app.poll_memory_optimize_at(std::time::Instant::now(), chrono::Utc::now(), false));
    });
}

#[test]
fn test_memory_optimize_queued_work_blocks_poll() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.memory_enabled = true;
        app.memory_optimize_enabled = Some(true);
        app.queued_messages.push("pending".to_string());
        assert!(!app.poll_memory_optimize_at(std::time::Instant::now(), chrono::Utc::now(), false));
    });
}

#[test]
fn test_memory_optimize_processing_blocks_poll() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.memory_enabled = true;
        app.memory_optimize_enabled = Some(true);
        app.is_processing = true;
        assert!(!app.poll_memory_optimize_at(std::time::Instant::now(), chrono::Utc::now(), false));
    });
}

#[test]
fn test_memory_optimize_pending_turn_blocks_poll() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.memory_enabled = true;
        app.memory_optimize_enabled = Some(true);
        app.pending_turn = true;
        assert!(!app.poll_memory_optimize_at(std::time::Instant::now(), chrono::Utc::now(), false));
    });
}

/// Save/restore guard for `JCODE_SSH_REMOTE`, which tests mutate: the var is
/// process-global, so a test that touches it must restore the prior value even
/// on panic (mirrors `with_ssh_remote_test_home`).
struct RestoreSshRemote(Option<std::ffi::OsString>);
impl RestoreSshRemote {
    fn set(value: &str) -> Self {
        let guard = RestoreSshRemote(jcode_env::var_os("JCODE_SSH_REMOTE"));
        crate::env::set_var("JCODE_SSH_REMOTE", value);
        guard
    }
    fn clear() -> Self {
        let guard = RestoreSshRemote(jcode_env::var_os("JCODE_SSH_REMOTE"));
        crate::env::remove_var("JCODE_SSH_REMOTE");
        guard
    }
}
impl Drop for RestoreSshRemote {
    fn drop(&mut self) {
        match self.0.take() {
            Some(value) => crate::env::set_var("JCODE_SSH_REMOTE", value),
            None => crate::env::remove_var("JCODE_SSH_REMOTE"),
        }
    }
}

#[test]
fn test_memory_optimize_ssh_remote_blocks_poll() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.memory_enabled = true;
        app.memory_optimize_enabled = Some(true);
        app.is_remote = true;
        let _restore = RestoreSshRemote::set("fixture-host");
        let now = std::time::Instant::now();
        app.app_started = now - std::time::Duration::from_secs(3600);
        assert!(!app.poll_memory_optimize_at(now, chrono::Utc::now(), false));
    });
}

#[test]
fn test_memory_optimize_remote_blocks_poll() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.memory_enabled = true;
        app.memory_optimize_enabled = Some(true);
        // Replay clients never poll, remote or not.
        app.is_replay = true;
        app.is_remote = true;
        let _restore = RestoreSshRemote::clear();
        let now = std::time::Instant::now();
        app.app_started = now - std::time::Duration::from_secs(3600);
        assert!(!app.poll_memory_optimize_at(now, chrono::Utc::now(), false));
    });
}

#[test]
fn test_memory_optimize_throttle_rejection_does_not_restamp() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.memory_enabled = true;
        app.memory_optimize_enabled = Some(true);
        let now = std::time::Instant::now();
        app.app_started = now - std::time::Duration::from_secs(3600);
        // Poll stamped 30s ago: rejection inside the 60s window must leave
        // the stamp alone so the wait is not restarted on every tick.
        let stamp = now - std::time::Duration::from_secs(30);
        app.memory_optimize.last_poll = Some(stamp);
        assert!(!app.poll_memory_optimize_at(now, chrono::Utc::now(), true));
        assert_eq!(
            app.memory_optimize.last_poll,
            Some(stamp),
            "throttled rejection must not move last_poll"
        );
        // 45s later (75s after the original stamp) the window has expired
        // and the pass fires, moving the stamp to the decision point.
        let later = now + std::time::Duration::from_secs(45);
        assert!(app.poll_memory_optimize_at(later, chrono::Utc::now(), true));
        assert_eq!(app.memory_optimize.last_poll, Some(later));
    });
}

#[test]
fn test_memory_optimize_remote_pass_queues_for_remote_dispatch() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.memory_enabled = true;
        app.memory_optimize_enabled = Some(true);
        // A daemon-attached remote client (not SSH) must fire the automatic
        // pass and stage the turn for `process_remote_followups` instead of
        // parking it on the local-only `pending_turn` flag.
        app.is_remote = true;
        let _restore = RestoreSshRemote::clear();
        let now = std::time::Instant::now();
        app.app_started = now - std::time::Duration::from_secs(3600);
        let utc = chrono::Utc::now();
        assert!(app.poll_memory_optimize_at(now, utc, false));
        assert!(!app.pending_turn, "remote pass must not set pending_turn");
        assert_eq!(
            app.queued_messages.len(),
            1,
            "remote pass must queue exactly one turn for remote dispatch"
        );
        let queued = app.queued_messages[0].clone();
        assert!(queued.contains("Optimize the long-term memory store"));
    });
}

#[test]
fn test_memory_optimize_replay_blocks_poll() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.memory_enabled = true;
        app.memory_optimize_enabled = Some(true);
        app.is_replay = true;
        assert!(!app.poll_memory_optimize_at(std::time::Instant::now(), chrono::Utc::now(), false));
    });
}

#[test]
fn test_memory_optimize_throttle_blocks_within_window() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.memory_enabled = true;
        app.memory_optimize_enabled = Some(true);
        let now = std::time::Instant::now();
        app.app_started = now - std::time::Duration::from_secs(3600);
        // Poll stamped 30s ago: inside the 60s throttle window, so blocked
        // even though idle and cooldown would allow a pass.
        app.memory_optimize.last_poll = Some(now - std::time::Duration::from_secs(30));
        assert!(!app.poll_memory_optimize_at(now, chrono::Utc::now(), true));
        // Stamped 61s ago: throttle expired, pass fires.
        app.memory_optimize.last_poll = Some(now - std::time::Duration::from_secs(61));
        assert!(app.poll_memory_optimize_at(now, chrono::Utc::now(), true));
    });
}

#[test]
fn test_memory_optimize_command_dispatch() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.memory_enabled = true;
        app.memory_optimize_enabled = None;
        assert!(super::commands::parse_memory_optimize_command("/memory_optimize run").is_some());
        assert!(super::commands::parse_memory_optimize_command("/memory_optimize bogus").is_some());
        assert_eq!(
            super::commands::parse_memory_optimize_command("/memory other"),
            None
        );
        // No session override: effective state follows config (default off).
        assert!(!super::commands::memory_optimize_effective_enabled(&app));
        app.memory_optimize_enabled = Some(true);
        assert!(super::commands::memory_optimize_effective_enabled(&app));
    });
}

// The undo journal is process-global; tests that touch it must serialize
// and clear any journal a panicked earlier test may have left behind. The
// lock is taken *inside* `with_temp_jcode_home`: its env lock is what stops
// a concurrent poll test from arming the journal mid-test, and a journal
// discard taken before waiting on that env lock would race exactly that.
fn journal_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    crate::memory::discard();
    guard
}

#[test]
fn test_memory_optimize_queue_arms_and_finish_discards_journal() {
    with_temp_jcode_home(|| {
        let _lock = journal_lock();
        let mut app = create_test_app();
        app.memory_enabled = true;
        super::commands::queue_memory_optimize_turn(
            &mut app,
            "queued".to_string(),
            "display".to_string(),
        );
        assert!(app.memory_optimize.armed, "idle pass must arm the journal");
        // Success path: reaching turn end discards the journal without
        // touching the store.
        super::local::finish_turn(&mut app);
        assert!(!app.memory_optimize.armed, "committed pass must disarm");
    });
}

// A pass queued behind a running turn must not arm at queue time: the
// interrupted turn's `finish_turn` discards the journal before the pass runs,
// leaving the pass with no rollback. It arms when its turn dispatches instead.
#[test]
fn test_memory_optimize_queued_pass_arms_at_dispatch_not_queue() {
    with_temp_jcode_home(|| {
        let _lock = journal_lock();
        let mut app = create_test_app();
        app.memory_enabled = true;
        app.is_processing = true;
        super::commands::queue_memory_optimize_turn(
            &mut app,
            "queued".to_string(),
            "display".to_string(),
        );
        assert!(!app.memory_optimize.armed, "queued pass must not own the journal yet");
        // The interrupted turn finishes and discards whatever was armed.
        super::local::finish_turn(&mut app);
        let queued = app.queued_messages.clone();
        let combined = queued.join("\n\n");
        assert!(
            crate::memory_optimize::is_optimize_prompt(&combined),
            "the queued pass must be recognizable at dispatch"
        );

        // Dispatch: the pass now owns its journal.
        app.arm_queued_memory_optimize_journal(&combined);
        assert!(app.memory_optimize.armed, "dispatched pass must own the journal");
        app.handle_turn_error("model exploded");
        assert!(!app.memory_optimize.armed, "failed pass must disarm");
    });
}

// Only the optimization prompt itself arms the journal: a queued user turn
// that does not carry it must never own the rollback journal.
#[test]
fn test_ordinary_queued_message_never_arms_journal() {
    with_temp_jcode_home(|| {
        let _lock = journal_lock();
        let mut app = create_test_app();
        app.memory_enabled = true;
        app.arm_queued_memory_optimize_journal("please fix the build");
        assert!(!app.memory_optimize.armed, "ordinary turn must not arm the journal");
    });
}

#[test]
fn test_memory_optimize_queue_while_armed_keeps_first_pass_rollback() {
    with_temp_jcode_home(|| {
        let _lock = journal_lock();
        // First pass arms the journal and is still in flight.
        let mut first = create_test_app();
        first.memory_enabled = true;
        super::commands::queue_memory_optimize_turn(
            &mut first,
            "queued".to_string(),
            "display".to_string(),
        );
        assert!(first.memory_optimize.armed, "first pass owns the journal");

        // A second run while the first is active must not clear the first
        // pass's rollback flag: its journal is still armed and only its own
        // finish/error path may consume it.
        let mut second = create_test_app();
        second.memory_enabled = true;
        super::commands::queue_memory_optimize_turn(
            &mut second,
            "queued".to_string(),
            "display".to_string(),
        );
        assert!(!second.memory_optimize.armed, "second pass gets no rollback");
        assert!(
            first.memory_optimize.armed,
            "first pass keeps its rollback ownership"
        );

        // The first pass failing still consumes its journal and rolls back.
        first.handle_turn_error("model exploded");
        assert!(!first.memory_optimize.armed, "failed pass disarms once done");
    });
}

#[test]
fn test_memory_optimize_turn_error_rolls_back_pass_writes() {
    with_temp_jcode_home(|| {
        let _lock = journal_lock();
        // Seed the store with one memory another session already saved.
        let manager = crate::memory::MemoryManager::new();
        let mut graph = crate::memory_graph::MemoryGraph::new();
        let mut entry = crate::memory_types::MemoryEntry::new(
            crate::memory_types::MemoryCategory::Fact,
            "survives",
        );
        entry.id = "outside".into();
        graph.memories.insert("outside".into(), entry);
        manager.save_global_graph(&graph).unwrap();

        let mut app = create_test_app();
        app.memory_enabled = true;
        super::commands::queue_memory_optimize_turn(
            &mut app,
            "queued".to_string(),
            "display".to_string(),
        );
        assert!(app.memory_optimize.armed);

        // The pass rewrites one entry and adds a new one through ordinary
        // tool saves, which carry the pass session; a concurrent session adds
        // another in between through the same save path.
        let pass_manager = manager.clone().with_writer(app.session_id());
        let mut pass = pass_manager.load_global_graph().unwrap();
        let mut rewritten = pass.memories.get_mut("outside").unwrap().clone();
        rewritten.content = "rewritten by pass".into();
        pass.memories.insert(rewritten.id.clone(), rewritten);
        let mut added = crate::memory_types::MemoryEntry::new(
            crate::memory_types::MemoryCategory::Fact,
            "added by pass",
        );
        added.id = "from-pass".into();
        pass.memories.insert("from-pass".into(), added);
        pass_manager.save_global_graph(&pass).unwrap();

        let other_manager = manager.clone().with_writer("other-session");
        let mut concurrent = other_manager.load_global_graph().unwrap();
        let mut other = crate::memory_types::MemoryEntry::new(
            crate::memory_types::MemoryCategory::Fact,
            "other session",
        );
        other.id = "concurrent".into();
        concurrent.memories.insert("concurrent".into(), other);
        other_manager.save_global_graph(&concurrent).unwrap();

        app.handle_turn_error("model exploded");
        assert!(!app.memory_optimize.armed, "failed pass must disarm");

        let after = manager.load_global_graph().unwrap();
        assert_eq!(after.memories["outside"].content, "survives");
        assert!(!after.memories.contains_key("from-pass"));
        assert!(
            after.memories.contains_key("concurrent"),
            "concurrent write from another session survives the rollback"
        );
    });
}

#[test]
fn test_memory_optimize_turn_error_without_armed_journal_is_silent() {
    with_temp_jcode_home(|| {
        let _lock = journal_lock();
        let mut app = create_test_app();
        app.memory_enabled = true;
        assert!(!app.memory_optimize.armed);
        // An ordinary failed turn owns no journal: no rollback message.
        app.handle_turn_error("plain failure");
        assert!(app.display_messages.iter().all(|m| {
            !m.content.contains("Memory optimization pass failed")
        }));
    });
}

#[test]
fn test_memory_optimize_remote_pass_never_arms_journal() {
    with_temp_jcode_home(|| {
        let _lock = journal_lock();
        let mut app = create_test_app();
        app.memory_enabled = true;
        app.is_remote = true;
        let _restore = RestoreSshRemote::clear();
        super::commands::queue_memory_optimize_turn(
            &mut app,
            "queued".to_string(),
            "display".to_string(),
        );
        assert!(!app.memory_optimize.armed, "remote pass cannot roll back");
    });
}
