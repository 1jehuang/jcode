#[test]
fn request_progress_tracks_the_visible_turn_and_changing_plan() {
    use crate::tui::TuiState;
    let _env = crate::storage::lock_test_env();
    let _render = crate::tui::ui::render_state_test_lock();
    let _pin = PinTodosEnvGuard::disable();
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_session_id = Some("progress-session".into());
    app.is_processing = true;
    app.onboarding_flow = None;
    app.onboarding_startup_checked = true;
    app.start_visible_turn();
    app.request_progress = Some(Default::default());
    let mut call = ToolCall {
        id: "step".into(),
        name: "todo".into(),
        input: serde_json::json!({"progress_pct":70,"update":[{"name":"Task","status":"completed"}]}),
        intent: None,
        thought_signature: None,
    };
    let push = |app: &mut App, statuses: &[&str]| {
        let todos: Vec<_> = statuses
            .iter()
            .enumerate()
            .map(|(i, status)| pinned_band_todo(&i.to_string(), "Task", status))
            .collect();
        app.receive_remote_todos(
            "progress-session".into(),
            serde_json::json!({"todos":todos,"plan":{},"goals":[]}).to_string(),
        );
    };
    push(&mut app, &["completed", "pending"]);
    assert_eq!(app.request_progress_pct(), Some(0)); // No stale pinned plan.
    app.note_tool_completed(&call, false);
    assert_eq!(app.request_progress_pct(), Some(60));
    app.status = ProcessingStatus::RunningTool("bash".into());
    call.name = "bash".into();
    call.intent = Some("Run integration tests".into());
    call.input = serde_json::json!({"command":"cargo test"});
    app.streaming_tool_calls.push(call.clone());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(96, 24)).unwrap();
    let screen = render_and_snap(&app, &mut terminal);
    assert!(
        screen.contains("~60% running bash") && screen.contains("Run integration tests"),
        "{screen}"
    );
    push(&mut app, &["completed", "pending", "pending", "pending"]);
    assert_eq!(app.request_progress_pct(), Some(47));
    app.note_tool_completed(&call, true);
    assert_eq!(app.request_progress_pct(), Some(25));
    push(&mut app, &["completed"]);
    assert_eq!(app.request_progress_pct(), Some(99));
    push(&mut app, &[]);
    assert_eq!(app.request_progress_pct(), Some(0));
    call.input = serde_json::json!({"progress_pct":100});
    app.note_tool_completed(&call, false);
    assert_eq!(app.request_progress_pct(), Some(99));
    app.clear_visible_turn_started();
    assert_eq!(app.request_progress_pct(), None);
    app.start_visible_turn();
    assert_ne!(app.request_progress_pct(), Some(99));
}

fn progress_with_saved_plan() -> (App, ToolCall) {
    let mut app = create_test_app();
    app.is_remote = true;
    app.remote_session_id = Some("progress-session".into());
    app.is_processing = true;
    app.request_progress = Some(Default::default());
    app.receive_remote_todos(
        "progress-session".into(),
        serde_json::json!({"todos":[pinned_band_todo("1", "Old", "completed")]}).to_string(),
    );
    let call = ToolCall {
        id: "step".into(),
        name: "todo".into(),
        input: serde_json::json!({"intent":"Read plan","phases":null,"update":null}),
        intent: None,
        thought_signature: None,
    };
    (app, call)
}

#[test]
fn request_progress_does_not_adopt_a_plan_on_read_or_failure() {
    use crate::tui::TuiState;
    let _env = crate::storage::lock_test_env();
    let (mut app, mut call) = progress_with_saved_plan();
    app.note_tool_completed(&call, false);
    assert_eq!(app.request_progress_pct(), Some(0));
    call.input = serde_json::json!({"update":[{"name":"Old","status":"completed"}]});
    app.note_tool_completed(&call, true);
    assert_eq!(app.request_progress_pct(), Some(0));
    app.note_tool_completed(&call, false);
    assert_eq!(app.request_progress_pct(), Some(99));
}

#[test]
fn request_progress_adopts_only_successful_batched_writes() {
    use crate::bus::{BatchProgress, BatchSubcallProgress, BatchSubcallState};
    use crate::tui::TuiState;
    let _env = crate::storage::lock_test_env();
    let (mut app, mut call) = progress_with_saved_plan();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _guard = runtime.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();
    let mut send = |app: &mut App, call: &ToolCall, state| {
        let running = matches!(state, BatchSubcallState::Running);
        let progress = BatchProgress {
            session_id: "progress-session".into(),
            tool_call_id: "batch".into(),
            total: 1,
            completed: usize::from(!running),
            last_completed: (!running).then(|| call.name.clone()),
            running: if running { vec![call.clone()] } else { vec![] },
            subcalls: vec![BatchSubcallProgress {
                index: 1,
                tool_call: call.clone(),
                state,
            }],
        };
        app.handle_server_event(
            crate::protocol::ServerEvent::BatchProgress { progress },
            &mut remote,
        );
    };
    send(&mut app, &call, BatchSubcallState::Succeeded);
    assert_eq!(app.request_progress_pct(), Some(0));
    call.input = serde_json::json!({"add":[{"name":"New","status":"pending"}]});
    send(&mut app, &call, BatchSubcallState::Running);
    assert_eq!(app.request_progress_pct(), Some(0));
    send(&mut app, &call, BatchSubcallState::Failed);
    assert_eq!(app.request_progress_pct(), Some(0));
    send(&mut app, &call, BatchSubcallState::Succeeded);
    app.receive_remote_todos(
        "progress-session".into(),
        serde_json::json!({"todos":[pinned_band_todo("1", "Old", "completed"),
            pinned_band_todo("2", "New", "pending")]})
        .to_string(),
    );
    assert_eq!(app.request_progress_pct(), Some(50));
    app.reset_request_progress();
    send(&mut app, &call, BatchSubcallState::Succeeded);
    assert_eq!(app.request_progress_pct(), Some(0)); // Replayed snapshot, not another write.
}
