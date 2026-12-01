//! Purpose: Verify report outcomes for disabled telemetry, empty sanitized text, send failure, receipts and secret redaction.
//! Invariants: Uses a temporary directory and a fake sender only; never contacts a network endpoint or reads user data.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/feedback/report_tests.rs
//! ├── crates/jcode-app-core/src/tool/feedback/report.rs
//! ├── external: anyhow [test]
//! ├── external: std [test]
//! └── external: tempfile [test]
use super::*;
use std::cell::RefCell;

const SECRET: &str = "ghp_FIXTUREsecretVALUE0123456789abcdef";

struct FakeSender {
    result: fn() -> Result<Option<String>>,
    seen: RefCell<Vec<String>>,
}

impl FakeSender {
    fn new(result: fn() -> Result<Option<String>>) -> Self {
        Self {
            result,
            seen: RefCell::new(Vec::new()),
        }
    }
}

impl ReportSender for FakeSender {
    fn send(&self, sanitized: &str) -> Result<Option<String>> {
        self.seen.borrow_mut().push(sanitized.to_string());
        (self.result)()
    }
}

fn request<'a>(
    raw: &'a str,
    dir: Option<&'a Path>,
    send: bool,
    enabled: bool,
) -> ReportRequest<'a> {
    ReportRequest {
        raw,
        draft_dir: dir,
        send,
        telemetry_enabled: enabled,
    }
}

#[test]
fn telemetry_disabled_is_not_sent_and_keeps_draft() {
    let dir = tempfile::tempdir().unwrap();
    let sender = FakeSender::new(|| Ok(Some("r".into())));
    let outcome = submit(
        request("picker crashed", Some(dir.path()), true, false),
        &sender,
    )
    .unwrap();
    assert!(matches!(
        outcome,
        ReportOutcome::NotSentTelemetryDisabled { draft: Some(_) }
    ));
    assert!(!outcome.left_machine());
    assert!(sender.seen.borrow().is_empty());
}

#[test]
fn empty_after_sanitizing_writes_and_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let sender = FakeSender::new(|| Ok(Some("r".into())));
    let outcome = submit(
        request(" \u{0007}\n\t ", Some(dir.path()), true, true),
        &sender,
    )
    .unwrap();
    assert_eq!(outcome, ReportOutcome::NotSentEmptyAfterSanitizing);
    assert!(!outcome.left_machine());
    assert!(sender.seen.borrow().is_empty());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn send_failure_is_not_success_and_draft_survives() {
    let dir = tempfile::tempdir().unwrap();
    let sender = FakeSender::new(|| anyhow::bail!("endpoint returned 503"));
    let outcome = submit(
        request("picker crashed", Some(dir.path()), true, true),
        &sender,
    )
    .unwrap();
    let ReportOutcome::SendFailed {
        error,
        draft: Some(path),
    } = &outcome
    else {
        panic!("unexpected {outcome:?}");
    };
    assert!(error.contains("503"));
    assert!(!outcome.left_machine());
    assert!(outcome.message().contains("not sent"));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "picker crashed");
}

#[test]
fn success_carries_the_receipt_the_sender_returned() {
    let sender = FakeSender::new(|| Ok(Some("evt-42".into())));
    let outcome = submit(request("picker crashed", None, true, true), &sender).unwrap();
    assert_eq!(
        outcome,
        ReportOutcome::Sent {
            receipt: "evt-42".into(),
            draft: None
        }
    );
    assert!(outcome.message().contains("evt-42"));
    assert_eq!(sender.seen.borrow().as_slice(), ["picker crashed"]);
}

#[test]
fn queue_without_receipt_is_not_reported_as_confirmed() {
    let sender = FakeSender::new(|| Ok(None));
    let outcome = submit(request("picker crashed", None, true, true), &sender).unwrap();
    assert_eq!(outcome, ReportOutcome::Queued { draft: None });
    assert!(outcome.message().contains("not confirmed"));
}

#[test]
fn secret_fixture_never_reaches_draft_or_sender() {
    let dir = tempfile::tempdir().unwrap();
    let raw = format!("login failed with {SECRET}\nAuthorization: Bearer {SECRET}");
    let sender = FakeSender::new(|| Ok(Some("r".into())));
    let outcome = submit(request(&raw, Some(dir.path()), true, true), &sender).unwrap();
    let ReportOutcome::Sent {
        draft: Some(path), ..
    } = outcome
    else {
        panic!()
    };
    let written = std::fs::read_to_string(path).unwrap();
    assert!(!written.contains(SECRET), "{written}");
    assert!(written.contains("login failed"));
    assert!(!sender.seen.borrow()[0].contains(SECRET));
}

#[test]
fn plain_vendor_keys_are_redacted() {
    for fixture in ["sk-ant-api03-FIXTUREonly0123", "sk-proj-FIXTUREonly0123"] {
        let text = sanitize_report(&format!("request failed with {fixture} today"));
        assert!(!text.contains("FIXTUREonly"), "{text}");
        assert!(text.contains("request failed"));
    }
}

#[test]
fn draft_only_never_calls_sender() {
    let dir = tempfile::tempdir().unwrap();
    let sender = FakeSender::new(|| Ok(Some("r".into())));
    let outcome = submit(request("note", Some(dir.path()), false, true), &sender).unwrap();
    assert!(matches!(outcome, ReportOutcome::Drafted { .. }));
    assert!(sender.seen.borrow().is_empty());
}
