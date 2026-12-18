//! Server-event tests for the ask_user chooser lifecycle: a DecisionRequest
//! closing fullscreen pickers, and BatchProgress retiring an expired nested
//! ask_user via the composed subcall request id.
use super::{create_test_app, handle_server_event};
use crate::protocol::ServerEvent;

/// A DecisionRequest arriving while a fullscreen picker overlay is open must
/// close the picker: the chooser owns the keyboard next, and a picker left
/// open would keep rendering fullscreen and hide the question.
#[test]
fn decision_request_closes_open_session_picker() {
    use crate::tui::session_picker::SessionPicker;

    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let _guard = rt.enter();
    let mut app = create_test_app();
    app.is_remote = true;
    app.is_processing = true;
    let empty_picker = SessionPicker::new_grouped(Vec::new(), Vec::new());
    app.session_picker_overlay = Some(std::cell::RefCell::new(empty_picker));
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    handle_server_event(
        &mut app,
        ServerEvent::DecisionRequest {
            request_id: "decision-call-1".to_string(),
            question: "Deploy now or stage first?".to_string(),
            options: vec![
                crate::protocol::DecisionOption {
                    label: "Deploy".to_string(),
                    detail: None,
                },
                crate::protocol::DecisionOption {
                    label: "Stage".to_string(),
                    detail: None,
                },
            ],
            tool_call_id: "call-1".to_string(),
        },
        &mut remote,
    );

    assert!(
        app.session_picker_overlay.is_none(),
        "the session picker must close so the chooser is visible"
    );
    assert!(
        app.pending_decision.is_some(),
        "the chooser must take over after the picker closes"
    );
}

/// ask_user inside batch composes request ids as
/// `decision-<len>:<parent>:<subcall>` (ToolContext::for_subcall). The
/// BatchProgress retire lookup must match that or an expired question keeps
/// the input locked until the turn ends.
#[test]
fn batch_progress_retires_ask_user_chooser_with_composed_request_id() {
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let _guard = rt.enter();
    let mut app = create_test_app();
    app.is_remote = true;
    app.is_processing = true;
    app.pending_decision = Some(crate::tui::app::PendingDecision {
        request_id: "decision-7:batch-1:batch-1-ask_user".to_string(),
        question: "Proceed?".to_string(),
        options: vec![("Yes".to_string(), None), ("No".to_string(), None)],
        selected: 0,
        answer_draft: String::new(),
    });
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    handle_server_event(
        &mut app,
        ServerEvent::BatchProgress {
            progress: crate::bus::BatchProgress {
                session_id: "session".to_string(),
                tool_call_id: "batch-1".to_string(),
                total: 1,
                completed: 1,
                last_completed: Some("ask_user".to_string()),
                running: Vec::new(),
                subcalls: vec![crate::bus::BatchSubcallProgress {
                    index: 1,
                    tool_call: crate::message::ToolCall {
                        id: "batch-1-ask_user".to_string(),
                        name: "ask_user".to_string(),
                        input: serde_json::json!({}),
                        intent: None,
                        thought_signature: None,
                    },
                    state: crate::bus::BatchSubcallState::Succeeded,
                }],
            },
        },
        &mut remote,
    );

    assert!(
        app.pending_decision.is_none(),
        "the expired ask_user chooser must be retired via the composed request id"
    );
}
