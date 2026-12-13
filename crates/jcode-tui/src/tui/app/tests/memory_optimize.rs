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
