//! Purpose: Verify /feedback usage, telemetry-off and sanitized-empty outcomes never claim the feedback was sent.
//! Invariants: Uses a fake sender only; never reaches the real telemetry queue or a network endpoint.
//! Outbound module/file tree:
//! crates/jcode-tui/src/tui/app/commands_feedback_tests.rs
//! ├── crates/jcode-app-core/src/tool/feedback/report.rs
//! ├── crates/jcode-tui/src/tui/app/commands_feedback.rs
//! ├── crates/jcode-tui/src/tui/app/tests/support_failover/part_01.rs
//! ├── external: anyhow [test]
//! └── external: std [test]
use super::*;
use crate::tui::app::tests::create_test_app;
use std::cell::RefCell;

#[derive(Default)]
struct FakeSender {
    seen: RefCell<Vec<String>>,
}

impl ReportSender for FakeSender {
    fn send(&self, sanitized: &str) -> anyhow::Result<Option<String>> {
        self.seen.borrow_mut().push(sanitized.to_string());
        Ok(None)
    }
}

fn last(app: &App) -> (String, String) {
    let message = app.display_messages.last().expect("a message");
    (message.role.clone(), message.content.clone())
}

#[test]
fn telemetry_off_says_not_sent_without_thanks() {
    let mut app = create_test_app();
    let sender = FakeSender::default();
    assert!(submit_feedback(
        &mut app,
        "/feedback picker crashed",
        false,
        &sender
    ));
    let (role, text) = last(&app);
    assert_eq!(role, "error");
    assert!(text.contains("not sent"), "{text}");
    assert!(
        text.contains("Use /telemetry to change that setting."),
        "{text}"
    );
    assert!(!text.to_lowercase().contains("thanks"), "{text}");
    assert!(sender.seen.borrow().is_empty());
}

#[test]
fn blank_input_shows_usage() {
    let mut app = create_test_app();
    let sender = FakeSender::default();
    assert!(submit_feedback(&mut app, "/feedback   ", true, &sender));
    assert_eq!(last(&app).1, "Usage: /feedback <your feedback>");
    assert!(sender.seen.borrow().is_empty());
}

#[test]
fn sanitized_to_nothing_is_not_sent() {
    let mut app = create_test_app();
    let sender = FakeSender::default();
    assert!(submit_feedback(
        &mut app,
        "/feedback \u{0007}",
        true,
        &sender
    ));
    let (role, text) = last(&app);
    assert_eq!(role, "error");
    assert!(text.contains("not sent"), "{text}");
    assert!(sender.seen.borrow().is_empty());
}

#[test]
fn enabled_feedback_is_queued() {
    let mut app = create_test_app();
    let sender = FakeSender::default();
    assert!(submit_feedback(
        &mut app,
        "/feedback picker crashed",
        true,
        &sender
    ));
    let (role, text) = last(&app);
    assert_eq!(role, "system");
    assert!(text.contains("queued"), "{text}");
    assert_eq!(*sender.seen.borrow(), vec!["picker crashed".to_string()]);
}
