// Pins /context (issue #2836) against two display bugs:
//
//   - tui_state.rs::context_snapshot must not fabricate a 25-tool / 12,500-char
//     fallback for tool definitions before the first turn measures them.
//   - state_ui.rs::`/context` must not report `compaction supported: no` purely
//     because the local provider is `InertRuntimeProvider` while the session is
//     attached to a remote jcode server that owns compaction.

#[test]
fn context_snapshot_does_not_fabricate_unmeasured_tool_defs() {
    let mut app = create_test_app();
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

#[test]
fn context_report_in_remote_mode_reports_server_compaction_as_supported() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_compaction_mode = Some(crate::config::CompactionMode::Semantic);
        app.input = "/context".to_string();
        app.submit_input();
        let msg = app
            .display_messages()
            .last()
            .expect("missing /context report");
        assert!(
            !msg.content.contains("supported: no"),
            "remote compaction (mode Semantic) must not be reported as supported: no: {}",
            msg.content,
        );
        assert!(
            msg.content.contains("supported: yes"),
            "remote compaction must be reported as supported: yes when the server advertised a mode: {}",
            msg.content,
        );
        assert!(
            msg.content.contains("semantic"),
            "the advertised server compaction mode should appear in /context: {}",
            msg.content,
        );
    });
}

#[test]
fn context_report_in_remote_mode_without_server_capability_reports_unknown() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.is_remote = true;
        app.remote_compaction_mode = None;
        app.input = "/context".to_string();
        app.submit_input();
        let msg = app
            .display_messages()
            .last()
            .expect("missing /context report");
        assert!(
            !msg.content.contains("supported: no"),
            "remote mode with no server capability info must not claim 'supported: no': {}",
            msg.content,
        );
        assert!(
            msg.content.contains("supported: unknown"),
            "remote mode without a server-advertised compaction mode should report 'supported: unknown': {}",
            msg.content,
        );
    });
}
