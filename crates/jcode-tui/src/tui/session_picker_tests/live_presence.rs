fn live_presence(session_id: &str, streaming: bool) -> crate::session::SessionPresence {
    crate::session::SessionPresence {
        session_id: session_id.to_string(),
        pid: std::process::id(),
        streaming,
        streaming_since: streaming
            .then(|| std::time::SystemTime::now() - std::time::Duration::from_secs(90)),
        internal: false,
    }
}

#[test]
fn test_active_filter_shows_only_live_sessions_ready_before_working() {
    let live_working = make_session("session_working", "alpha", false, SessionStatus::Active);
    let live_ready = make_session("session_ready", "beta", false, SessionStatus::Active);
    let dead = make_session("session_dead", "dead", false, SessionStatus::Closed);

    let mut picker = SessionPicker::new(vec![live_working, live_ready, dead]);
    picker.activate_active_filter();
    picker.set_live_presence_for_test(vec![
        live_presence("session_working", true),
        live_presence("session_ready", false),
    ]);

    let visible: Vec<&str> = picker
        .visible_session_iter()
        .map(|session| session.id.as_str())
        .collect();
    // Only live sessions appear; the ready one is triaged above the working one.
    assert_eq!(visible, vec!["session_ready", "session_working"]);

    let ready = picker
        .visible_session_iter()
        .find(|session| session.id == "session_ready")
        .expect("ready visible");
    let working = picker
        .visible_session_iter()
        .find(|session| session.id == "session_working")
        .expect("working visible");
    assert!(!picker.session_is_streaming(ready));
    assert!(picker.session_is_streaming(working));
    assert!(picker.session_streaming_duration(working).is_some());
}

#[test]
fn test_running_rows_show_spinner_state_and_ready_rows_show_age() {
    let live_working = make_session("session_working", "alpha", false, SessionStatus::Active);
    let live_ready = make_session("session_ready", "beta", false, SessionStatus::Closed);
    let mut picker = SessionPicker::new(vec![live_working, live_ready]);
    picker.activate_active_filter();
    picker.set_live_presence_for_test(vec![
        live_presence("session_working", true),
        live_presence("session_ready", false),
    ]);

    let working = picker
        .visible_session_iter()
        .find(|session| session.id == "session_working")
        .cloned()
        .expect("working visible");
    let ready = picker
        .visible_session_iter()
        .find(|session| session.id == "session_ready")
        .cloned()
        .expect("ready visible");

    let working_lines = picker.render_session_item_lines(&working, false);
    let working_text = working_lines
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(working_text.contains("running"), "{working_text}");
    assert!(!working_text.contains("ago"), "{working_text}");

    let first_frame = picker
        .render_session_item_lines_at_frame(&working, false, 0)
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    let second_frame = picker
        .render_session_item_lines_at_frame(&working, false, 1)
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(first_frame.contains('⠋'), "{first_frame}");
    assert!(second_frame.contains('⠙'), "{second_frame}");
    assert!(picker.has_visible_running_sessions());

    let ready_lines = picker.render_session_item_lines(&ready, false);
    let ready_text = ready_lines
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !ready_text.contains("ready"),
        "unexpected ready badge: {ready_text}"
    );
    // Live presence overrides the stale persisted "closed" status.
    assert!(
        !ready_text.contains("closed"),
        "live session must not render as closed: {ready_text}"
    );
    for row in [ready_lines[1].to_string()] {
        for status in ["✓", "●", "▶", "active", "ready", "working"] {
            assert!(!row.contains(status), "unexpected {status}: {row}");
        }
        assert!(row.contains("ago"), "{row}");
    }
}

#[test]
fn test_current_session_row_is_labeled() {
    let session = make_session("session_self", "self", false, SessionStatus::Active);
    let mut picker = SessionPicker::new(vec![session.clone()]);
    picker.set_current_session_id(Some("session_self".to_string()));

    let lines = picker.render_session_item_lines(&session, false);
    let text = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
    assert!(
        text.contains("current"),
        "expected current label, got: {text}"
    );
}

#[test]
fn test_recent_window_close_boosts_old_transcript_above_newer_messages_and_saved_rows() {
    let mut old = make_session("closure_old", "old", false, SessionStatus::Active);
    old.last_message_time = Utc::now() - ChronoDuration::days(10);
    old.saved = true;
    let newer = make_session("closure_new", "newer", false, SessionStatus::Closed);
    let mut picker = SessionPicker::new(vec![newer, old]);
    picker
        .recent_window_closures
        .insert("closure_old".into(), Utc::now());
    picker
        .live_presence
        .insert("closure_old".into(), live_presence("closure_old", true));
    picker.rebuild_items();
    let ids: Vec<_> = picker
        .visible_session_iter()
        .map(|s| s.id.as_str())
        .collect();
    assert_eq!(ids, ["closure_old", "closure_new"]);
    let closed = picker.visible_session_iter().next().unwrap();
    let text = picker
        .render_session_item_lines(closed, false)
        .iter()
        .map(line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!text.contains("just closed"), "{text}");
    assert!(text.contains("running"), "{text}");
    assert!(!picker.session_recently_closed(picker.visible_session_iter().nth(1).unwrap()));
}

#[test]
fn test_recent_window_close_promotes_orphan_above_server_group_without_duplicates() {
    let grouped = make_session("closure_group", "group", false, SessionStatus::Closed);
    let old = make_session(
        "closure_orphan",
        "orphan",
        false,
        SessionStatus::Crashed { message: None },
    );
    let mut picker = SessionPicker::new_grouped(
        vec![ServerGroup {
            name: "server".into(),
            icon: "server".into(),
            version: "v1".into(),
            git_hash: String::new(),
            is_running: true,
            sessions: vec![grouped],
        }],
        vec![old],
    );
    picker
        .recent_window_closures
        .insert("closure_orphan".into(), Utc::now());
    picker.rebuild_items();
    let ids: Vec<_> = picker
        .visible_session_iter()
        .map(|s| s.id.as_str())
        .collect();
    assert_eq!(ids, ["closure_orphan", "closure_group"]);
}

#[test]
fn test_recent_window_close_expires_and_rejects_future_timestamps_and_current_session() {
    let session = make_session("closure_expiry", "expiry", false, SessionStatus::Closed);
    let mut picker = SessionPicker::new(vec![session.clone()]);
    for time in [
        Utc::now() - ChronoDuration::seconds(31),
        Utc::now() + ChronoDuration::seconds(10),
    ] {
        picker
            .recent_window_closures
            .insert(session.id.clone(), time);
        assert!(!picker.session_recently_closed(&session));
    }
    picker
        .recent_window_closures
        .insert(session.id.clone(), Utc::now());
    assert!(picker.session_recently_closed(&session));
    picker.set_current_session_id(Some(session.id.clone()));
    assert!(!picker.session_recently_closed(&session));
}

#[test]
fn test_maybe_refresh_live_presence_throttles_and_detects_changes() {
    let session = make_session("session_live", "live", false, SessionStatus::Active);
    let mut picker = SessionPicker::new(vec![session]);
    picker.activate_active_filter();
    // Freshly injected snapshot: refresh is throttled, nothing changes.
    picker.set_live_presence_for_test(vec![live_presence("session_live", true)]);
    assert!(!picker.maybe_refresh_live_presence());
}

#[test]
fn test_expired_closure_alone_still_reports_a_change() {
    // A closure that ages out of the recent window changes neither the live
    // presence snapshot nor the cloud poll, so its expiry reaches callers
    // only through `closures_changed`. If that flag stays out of the return
    // value, an idle picker keeps the promoted row order until an unrelated
    // event repaints it (Greptile round 4).
    let mut picker = SessionPicker::new(vec![make_session(
        "closure_expired",
        "expired",
        false,
        SessionStatus::Closed,
    )]);
    picker
        .recent_window_closures
        .insert("closure_expired".into(), Utc::now());
    picker.rebuild_items();
    assert!(picker.session_recently_closed(picker.all_sessions.first().unwrap()));
    // Age the closure past `resume_recent_close_seconds` (default window),
    // then run the refresh on an otherwise-unchanged picker: the rebuild
    // must drop the promoted row AND the method must report the change.
    picker
        .recent_window_closures
        .insert(
            "closure_expired".into(),
            Utc::now() - ChronoDuration::days(1),
        );
    picker.live_presence_refreshed_at = None;
    assert!(picker.maybe_refresh_live_presence());
    assert!(!picker.session_recently_closed(picker.all_sessions.first().unwrap()));
}

#[test]
fn test_latest_view_sorts_strictly_by_recency_without_triage() {
    // Oldest first in the input vector so the test proves the sort, not the
    // insertion order.
    let mut oldest = make_session("oldest", "oldest", false, SessionStatus::Closed);
    oldest.last_message_time = Utc::now() - ChronoDuration::hours(5);
    let mut newer = make_session("newer", "newer", false, SessionStatus::Closed);
    newer.last_message_time = Utc::now() - ChronoDuration::hours(2);
    let mut newest = make_session("newest", "newest", false, SessionStatus::Closed);
    newest.last_message_time = Utc::now() - ChronoDuration::minutes(1);

    let mut picker = SessionPicker::new(vec![oldest, newer, newest]);
    picker.set_current_dir(Some("/tmp".to_string()));
    picker.set_live_presence_for_test(vec![live_presence("newer", false)]);
    picker.cycle_filter_mode();
    assert_eq!(picker.filter_mode, SessionFilterMode::Cloud);
    picker.cycle_filter_mode();
    assert_eq!(picker.filter_mode, SessionFilterMode::Latest);

    // Flat newest-first list: no headers, no running-state float, current-dir
    // pinning does not apply (every session lives in /tmp here anyway).
    let ids: Vec<&str> = picker
        .visible_session_iter()
        .map(|session| session.id.as_str())
        .collect();
    assert_eq!(ids, vec!["newest", "newer", "oldest"]);
    assert_eq!(picker.items.len(), picker.visible_sessions.len());
    assert!(
        picker
            .items
            .iter()
            .all(|item| matches!(item, PickerItem::Session))
    );
}

#[test]
fn test_latest_view_groups_flatten_by_recency_across_groups() {
    // Grouped layout must produce the same flat newest-first list: sessions
    // from different server groups and orphans interleave by last activity,
    // with no group headers.
    let mut older_group = make_session("group_older", "older", false, SessionStatus::Closed);
    older_group.last_message_time = Utc::now() - ChronoDuration::hours(3);
    let mut group_newest = make_session("group_newest", "newest", false, SessionStatus::Closed);
    group_newest.last_message_time = Utc::now() - ChronoDuration::minutes(1);
    let mut orphan_middle = make_session("orphan_middle", "middle", false, SessionStatus::Closed);
    orphan_middle.last_message_time = Utc::now() - ChronoDuration::hours(1);

    let groups = vec![ServerGroup {
        name: "main".to_string(),
        icon: "🛰".to_string(),
        version: "v0.1.0".to_string(),
        git_hash: "abc1234".to_string(),
        is_running: true,
        sessions: vec![older_group, group_newest],
    }];
    let mut picker = SessionPicker::new_grouped(groups, vec![orphan_middle]);
    picker.cycle_filter_mode(); // All -> Cloud
    assert_eq!(picker.filter_mode, SessionFilterMode::Cloud);
    picker.cycle_filter_mode(); // Cloud -> Latest
    assert_eq!(picker.filter_mode, SessionFilterMode::Latest);

    let ids: Vec<&str> = picker
        .visible_session_iter()
        .map(|session| session.id.as_str())
        .collect();
    assert_eq!(ids, vec!["group_newest", "orphan_middle", "group_older"]);
    assert_eq!(picker.items.len(), picker.visible_sessions.len());
    assert!(
        picker
            .items
            .iter()
            .all(|item| matches!(item, PickerItem::Session))
    );
}

#[test]
fn test_working_filter_shows_only_streaming_sessions() {
    let live_working = make_session("session_working", "alpha", false, SessionStatus::Active);
    let live_ready = make_session("session_ready", "beta", false, SessionStatus::Active);
    let dead = make_session("session_dead", "dead", false, SessionStatus::Closed);

    let mut picker = SessionPicker::new(vec![live_working, live_ready, dead]);

    // Cycle from All into the Working view like the 's' key does. Cycling into
    // a live view re-snapshots presence from the real registry, so the
    // synthetic snapshot is injected after landing in the view, exactly like
    // the presence poll would deliver it.
    picker.cycle_filter_mode(); // Latest
    picker.cycle_filter_mode(); // CurrentDir
    picker.cycle_filter_mode(); // CatchUp
    picker.cycle_filter_mode(); // Saved
    picker.cycle_filter_mode(); // Cloud
    picker.cycle_filter_mode(); // Active
    picker.cycle_filter_mode(); // Working
    assert_eq!(picker.filter_mode, SessionFilterMode::Working);
    picker.set_live_presence_for_test(vec![
        live_presence("session_working", true),
        live_presence("session_ready", false),
    ]);

    let visible: Vec<&str> = picker
        .visible_session_iter()
        .map(|session| session.id.as_str())
        .collect();
    // Only the still-streaming session shows; the live-but-idle one is ready
    // for input, not working, and the dead one is neither.
    assert_eq!(visible, vec!["session_working"]);
    assert!(
        picker
            .visible_session_iter()
            .all(|session| picker.session_is_streaming(session))
    );

    // 'S' cycles back through Active, not straight to All.
    picker.cycle_filter_mode_backwards();
    assert_eq!(picker.filter_mode, SessionFilterMode::Active);

    // When the stream ends, the Working view drops the session on the next
    // presence refresh.
    picker.cycle_filter_mode(); // back to Working
    picker.set_live_presence_for_test(vec![live_presence("session_working", false)]);
    assert_eq!(picker.filter_mode, SessionFilterMode::Working);
    assert_eq!(picker.visible_sessions.len(), 0);
}
