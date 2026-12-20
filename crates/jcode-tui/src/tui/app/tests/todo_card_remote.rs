#[test]
fn ssh_pinned_todos_arrive_before_history_and_survive_it() {
    if super::commands_dispatch::ssh_test_runs_in_child(
        "ssh_pinned_todos_arrive_before_history_and_survive_it",
    ) {
        return;
    }
    let _env_lock = crate::storage::lock_test_env();
    let _render_lock = crate::tui::ui::render_state_test_lock();
    let _pin = PinTodosEnvGuard::enable();
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_session_id = None;
    app.resume_session_id = Some("remote-early-todos".into());
    app.onboarding_flow = None;
    app.onboarding_startup_checked = true;
    crate::todo::save_todos(
        "remote-early-todos",
        &[pinned_band_todo(
            "local",
            "Unrelated local todo must not leak",
            "pending",
        )],
    )
    .unwrap();
    app.refresh_pinned_todos_now();
    assert!(app.pinned_todos_payload_ref().is_none());
    let payload = serde_json::json!({
        "todos": [pinned_band_todo("remote", "Authoritative early remote task", "pending")],
        "plan": {}, "goals": []
    })
    .to_string();
    app.receive_remote_todos("wrong-remote-session".into(), payload.clone());
    assert!(app.remote_todos_payload.is_none());
    let started = std::time::Instant::now();
    app.receive_remote_todos("remote-early-todos".into(), payload);
    assert!(
        app.remote_session_id.is_none(),
        "todo snapshot must not claim the connection's session"
    );
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    let text = render_and_snap(&app, &mut terminal);
    assert!(text.contains("Authoritative early remote task"), "{text}");
    assert!(!text.contains("Unrelated local todo"), "{text}");
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    eprintln!(
        "authoritative pre-History todo rendered in {:?}",
        started.elapsed()
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime_guard = runtime.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    let history = serde_json::from_value(serde_json::json!({
        "type": "history", "id": 1, "session_id": "remote-early-todos",
        "messages": [], "mcp_servers": [], "skills": [], "all_sessions": []
    }))
    .unwrap();
    app.handle_server_event(history, &mut remote);
    assert!(app.remote_todos_payload.is_some());
    assert!(
        app.pinned_todos_payload_ref()
            .unwrap()
            .contains("Authoritative early remote task")
    );
    // An old payload must still be rejected after the session is established.
    app.receive_remote_todos("wrong-remote-session".into(), "{}".into());
    assert!(
        app.pinned_todos_payload_ref()
            .unwrap()
            .contains("Authoritative early remote task")
    );
    crate::todo::save_todos("remote-early-todos", &[]).unwrap();
}

#[test]
fn ssh_todos_command_renders_remote_card() {
    if super::commands_dispatch::ssh_test_runs_in_child("ssh_todos_command_renders_remote_card") {
        return;
    }
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_session_id = Some("remote-render-test".into());
    assert!(super::commands_dispatch::dispatch_local_command(
        &mut app, "/todos"
    ));
    assert!(app.remote_todos_refresh_due());
    assert!(
        !app.remote_todos_refresh_due(),
        "refresh requests are throttled"
    );
    app.receive_remote_todos("remote-render-test".into(), serde_json::json!({
        "todos": [{"id":"remote-task", "content":"Cloud todo visible", "priority":"high", "status":"pending"}],
        "plan": {}, "goals": []
    }).to_string());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| crate::tui::ui::draw(frame, &app))
        .unwrap();
    let text: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(text.contains("Cloud todo visible"), "{text}");
    assert!(!text.contains("unavailable in SSH"), "{text}");
}

#[test]
fn remote_todos_render_and_refresh_without_reading_local_todos() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_session_id = Some("cloud-todos-test".into());
    let payload = |status: &str| {
        serde_json::json!({
        "todos": [{"id":"cloud-only", "content":"Remote task", "priority":"high", "status":status}],
        "plan": {}, "goals": []
    }).to_string()
    };
    app.receive_remote_todos("cloud-todos-test".into(), payload("pending"));
    app.toggle_todo_card();
    let card = app
        .display_messages
        .iter()
        .find(|m| m.role == "todos")
        .unwrap();
    assert!(card.content.contains("Remote task"));
    app.receive_remote_todos("cloud-todos-test".into(), payload("completed"));
    let card = app
        .display_messages
        .iter()
        .find(|m| m.role == "todos")
        .unwrap();
    assert!(card.content.contains("completed"));
    app.set_todos_view_enabled(true, true);
    assert!(app.todos_view_markdown.contains("Remote task"));

    // Late replies and cached state from the old session must not leak.
    app.remote_session_id = Some("another-cloud-session".into());
    app.receive_remote_todos("cloud-todos-test".into(), payload("pending"));
    app.refresh_todo_card_if_needed();
    let card = app
        .display_messages
        .iter()
        .find(|m| m.role == "todos")
        .unwrap();
    assert!(!card.content.contains("Remote task"));
}

#[test]
fn gateway_lane_status_uses_live_worker_rows_and_ignores_stale_samples() {
    let _env_lock = crate::storage::lock_test_env();
    let _render_lock = crate::tui::ui::render_state_test_lock();
    let _pin = PinTodosEnvGuard::enable();
    let mut app = create_test_app();
    app.is_remote = true;
    app.onboarding_flow = None;
    app.onboarding_startup_checked = true;
    app.push_display_message(DisplayMessage::system("Start the hosted plan"));
    let id = "hosted-live-worker-card";
    app.remote_session_id = Some(id.into());
    let parser = "gateway-swarm:::parser";
    let proofs = "gateway-swarm:::proofs";
    let lane = |name: &str, owner: &str| {
        let mut a = pinned_band_todo(name, "Check files", "in_progress");
        a.stage = Some(1);
        a.group = Some(name.into());
        a.assigned_to = Some(owner.into());
        a
    };
    let mut card = serde_json::json!({
        "todos":[lane("parser", parser), lane("proofs", proofs)], "plan":{}, "goals":[],
        "workers":{(parser):"running", (proofs):"running:Run tests"},
        "worker_live":{
            (parser):{"phase":"thinking", "elapsed_ms":12300, "input_tokens":12000, "output_tokens":456, "output_tps_milli":12500},
            (proofs):{"phase":"running_tool", "elapsed_ms":7000, "tool_name":"bash", "tool_intent":"Run tests"}
        }
    });
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(150, 32)).unwrap();
    for phase in ["thinking", "streaming"] {
        card["worker_live"][parser]["phase"] = phase.into();
        assert!(app.receive_remote_todos(id.into(), card.to_string()));
        let text = render_and_snap(&app, &mut terminal);
        let parser_row = text
            .lines()
            .find(|row| row.contains("parser 🦊"))
            .unwrap_or_else(|| panic!("{text}"));
        let proof_row = text
            .lines()
            .find(|row| row.contains("proofs 🐼"))
            .unwrap_or_else(|| panic!("{text}"));
        for label in [phase, "12s", "↑12k ↓456", "12.5 tps"] {
            assert!(parser_row.contains(label), "missing {label}: {text}");
        }
        assert!(
            proof_row.contains("bash")
                && proof_row.contains("Run tests")
                && proof_row.contains("7s"),
            "{text}"
        );
        for row in [parser_row, proof_row] {
            assert_eq!(
                row.chars()
                    .filter(|ch| jcode_tui_style::theme::is_activity_indicator_frame(
                        &ch.to_string()
                    ))
                    .count(),
                1,
                "{row}"
            );
            assert!(
                !row.contains("Running") && !row.contains("Check files"),
                "{row}"
            );
        }
    }
    card["workers"][parser] = "stopped".into();
    assert!(app.receive_remote_todos(id.into(), card.to_string()));
    let text = render_and_snap(&app, &mut terminal);
    assert!(
        text.contains("Stopped") && !text.contains("12.5 tps"),
        "{text}"
    );
    app.disconnect_todo_workers();
    let text = render_and_snap(&app, &mut terminal);
    assert!(
        !text.contains("Run tests") && text.contains("Check files"),
        "{text}"
    );
    assert!(!crate::tui::TuiState::has_live_todo_worker(&app));
}

#[test]
fn gateway_lane_status_repaints_pinned_spinner_and_clears_on_disconnect() {
    let _env_lock = crate::storage::lock_test_env();
    let _render_lock = crate::tui::ui::render_state_test_lock();
    let _pin = PinTodosEnvGuard::enable();
    let mut app = create_test_app();
    app.is_remote = true;
    app.onboarding_flow = None;
    app.onboarding_startup_checked = true;
    app.push_display_message(DisplayMessage::system("Start the hosted plan"));
    let id = "hosted-worker-card";
    app.remote_session_id = Some(id.into());
    let worker = "gateway-swarm:::test";
    let mut a = pinned_band_todo("a", "Verify changes", "in_progress");
    a.stage = Some(1);
    a.group = Some("checks".into());
    a.assigned_to = Some(worker.into());
    let mut b = pinned_band_todo("b", "Release", "pending");
    b.stage = Some(2);
    let mut card = serde_json::json!({"todos": [a, b], "plan": {}, "goals": []});
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 30)).unwrap();
    for (status, task_status, label) in [
        ("", "pending", ""),
        ("running", "pending", "Running"),
        ("running", "in_progress", "Running"),
        ("running:  Check: UI\nextra", "in_progress", "Check: UI"),
        ("running: ", "in_progress", "Running"),
        ("running:Test", "in_progress", "Test"),
        ("failed", "in_progress", "Failed"),
        ("stopped", "in_progress", "Stopped"),
        ("completed", "in_progress", "Worker finished"),
        ("running", "in_progress", "Running"),
        ("disconnect", "in_progress", ""),
    ] {
        if status == "disconnect" {
            app.disconnect_todo_workers();
        } else {
            if !status.is_empty() {
                card["workers"] = serde_json::json!({(worker): status});
            }
            card["todos"][0]["status"] = task_status.into();
            assert!(app.receive_remote_todos(id.into(), card.to_string()));
        }
        let text = render_and_snap(&app, &mut terminal);
        let lane = text
            .lines()
            .find(|line| line.contains("Verify changes"))
            .unwrap_or_else(|| panic!("{text}"));
        assert!(
            lane.contains("checks 🦊") && lane.contains(label),
            "{status}: {text}"
        );
        let spinning = lane
            .chars()
            .any(|ch| jcode_tui_style::theme::is_activity_indicator_frame(&ch.to_string()));
        assert_eq!(spinning, status.starts_with("running"), "{status}: {text}");
        assert_eq!(lane.contains("Running"), label == "Running");
        assert!(!lane.contains("extra"));
        assert_eq!(crate::tui::TuiState::has_live_todo_worker(&app), spinning);
        assert!(!lane.contains("✓"));
        assert_eq!(lane.contains("○"), task_status == "pending");
    }
}
