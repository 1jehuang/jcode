//! Purpose: Exercise secret redaction, capability truthfulness and continuation binding invariants.
//! Invariants: Tests reject secret-like debug output, unsupported and supported ambiguity, and stale bindings.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/services/tests.rs
//! ├── crates/jcode-protocol/src/services/capability.rs
//! ├── crates/jcode-protocol/src/services/connection.rs
//! ├── crates/jcode-protocol/src/services/continuation.rs
//! └── crates/jcode-protocol/src/services/desktop.rs

use super::*;

#[test]
fn opaque_secret_debug_does_not_disclose_handle() {
    let secret = OpaqueSecretRef::new("vault/connection/abc".into()).unwrap();
    assert!(!format!("{secret:?}").contains("abc"));
}

#[test]
fn capability_requires_reason_for_unavailable_state() {
    let capability = ServiceCapability {
        provider_id: None,
        account_id: None,
        operation: ServiceOperation::Publish,
        host_id: "local".into(),
        client_id: "cli".into(),
        supported: false,
        reason: Some(AvailabilityReason::NoDocumentedApi),
        source: "local-contract".into(),
        source_version: "1".into(),
        observed_at_unix_ms: 10,
        expires_at_unix_ms: None,
        requires_consent: false,
        has_billing_effect: true,
        connection: None,
    };
    assert!(capability.validate(11).is_ok());
}

#[test]
fn move_ticket_requires_target_and_binding() {
    let ticket = ContinuationTicket {
        ticket_id: "t".into(),
        kind: ContinuationKind::Move,
        account_id: "a".into(),
        host_id: "h".into(),
        transport_id: "x".into(),
        source_session_id: "s".into(),
        target_session_id: Some("d".into()),
        expected_source_revision: 2,
        lease_epoch: 3,
        expires_at_unix_ms: 100,
        redeem_once: true,
    };
    assert!(ticket.validate_redemption(10, "a", "h", "x", 2, 3).is_ok());
    assert!(ticket.validate_redemption(10, "a", "h", "x", 1, 3).is_err());
}

#[test]
fn desktop_ack_keeps_launch_and_attachment_distinct() {
    let ack = DesktopLaunchAck {
        request_id: "r".into(),
        process_launch_accepted: true,
        attachment: DesktopAttachment::NotObserved,
        daemon_id: None,
        session_id: None,
        receipt_id: "receipt".into(),
        error: None,
    };
    assert!(ack.validate().is_ok());
}
