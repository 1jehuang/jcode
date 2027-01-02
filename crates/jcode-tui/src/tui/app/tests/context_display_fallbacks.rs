// Pins /context (issue #2836) against two display bugs:
//
//   - tui_state.rs::context_snapshot must not fabricate a 25-tool / 12,500-char
//     fallback for tool definitions before the first turn measures them.
//   - state_ui.rs::`/context` must not report `compaction supported: no` purely
//     because the local provider is `InertRuntimeProvider` while the session is
//     attached to a remote jcode server that owns compaction.

#[test]
fn context_snapshot_does_not_fabricate_unmeasured_tool_defs() {
    let app = create_test_app();
    let snap = app.context_snapshot();
    let info = snap.info.expect("context_snapshot should return info");
    assert_eq!(
        info.tool_defs_count, 0,
        "unmeasured tool_defs_count must stay 0, not be fabricated as 25: got {}",
        info.tool_defs_count,
    );
    assert_eq!(
        info.tool_defs_chars, 0,
        "unmeasured tool_defs_chars must stay 0, not be fabricated as 12500: got {}",
        info.tool_defs_chars,
    );
    assert!(
        info.total_chars < 12_500,
        "total_chars ({}) must not include a fabricated 12,500-char tool-def payload",
        info.total_chars,
    );
}

#[test]
fn context_report_omits_fabricated_tool_def_fallback() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.input = "/context".to_string();
        app.submit_input();
        let msg = app
            .display_messages()
            .last()
            .expect("missing /context report");
        assert!(
            !msg.content.contains("across 25 tools"),
            "/context must not report the hard-coded 25-tool fallback: {}",
            msg.content,
        );
        assert!(
            !msg.content.contains("12500 chars across"),
            "/context must not report the hard-coded 12,500-char fallback: {}",
            msg.content,
        );
    });
}

// Deliver `History` as wire JSON, the way a server does. `supports_compaction` is
// omitted when None, matching servers that predate the field.
fn context_report_after_history(
    app: &mut App,
    remote: &mut crate::tui::backend::RemoteConnection,
    provider: &str,
    supports_compaction: Option<bool>,
) -> String {
    let mut history = serde_json::json!({
        "type": "history",
        "id": 1,
        "session_id": "ses_context_compaction",
        "messages": [],
        "provider_name": provider,
        "provider_model": format!("{provider}-model"),
        "compaction_mode": "semantic",
    });
    if let Some(supported) = supports_compaction {
        history["supports_compaction"] = supported.into();
    }
    app.handle_server_event(serde_json::from_value(history).unwrap(), remote);
    remote_context_report(app)
}

fn remote_context_report(app: &mut App) -> String {
    app.input = "/context".to_string();
    app.submit_input();
    app.display_messages()
        .last()
        .expect("missing /context report")
        .content
        .clone()
}

fn with_remote_context_app(
    check: impl FnOnce(&mut App, &mut crate::tui::backend::RemoteConnection),
) {
    with_temp_jcode_home(|| {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut app = create_test_app();
        app.is_remote = true;
        check(
            &mut app,
            &mut crate::tui::backend::RemoteConnection::dummy(),
        );
    });
}

#[test]
fn context_report_in_remote_mode_reports_supported_server_compaction() {
    with_remote_context_app(|app, remote| {
        let report = context_report_after_history(app, remote, "openai", Some(true));
        assert!(report.contains("supported: yes"), "{report}");
        assert!(report.contains("mode: semantic"), "{report}");
    });
}

// Cursor's supports_compaction() is false, but its server still sends a mode.
#[test]
fn context_report_in_remote_mode_reports_unsupported_server_compaction() {
    with_remote_context_app(|app, remote| {
        let report = context_report_after_history(app, remote, "cursor", Some(false));
        assert!(!report.contains("supported: yes"), "{report}");
        assert!(report.contains("supported: no"), "{report}");
    });
}

#[test]
fn context_report_in_remote_mode_without_server_capability_reports_unknown() {
    with_remote_context_app(|app, remote| {
        let report = context_report_after_history(app, remote, "cursor", None);
        assert!(report.contains("supported: unknown"), "{report}");
    });
}

#[test]
fn context_report_in_remote_mode_drops_compaction_support_on_provider_switch() {
    with_remote_context_app(|app, remote| {
        let report = context_report_after_history(app, remote, "openai", Some(true));
        assert!(report.contains("supported: yes"), "{report}");

        let model_changed = serde_json::json!({
            "type": "model_changed",
            "id": 2,
            "model": "cursor-model",
            "provider_name": "cursor",
        });
        app.handle_server_event(serde_json::from_value(model_changed).unwrap(), remote);
        let report = remote_context_report(app);
        assert!(report.contains("supported: unknown"), "{report}");

        let report = context_report_after_history(app, remote, "cursor", Some(false));
        assert!(report.contains("supported: no"), "{report}");
    });
}
