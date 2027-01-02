use super::*;

#[test]
fn revoked_account_reports_successful_cleanup() {
    let message = revoked_account_status_message(Ok(true));
    assert!(message.contains("Local credentials were cleared"));
    assert!(message.contains("/account jcode login"));
}

#[test]
fn rejected_override_preserves_saved_login_and_explains_recovery() {
    let message = revoked_account_status_message(Ok(false));
    assert!(message.contains("No saved login was cleared"));
    assert!(message.contains("JCODE_API_KEY"));
    assert!(!message.contains("revoked or expired"));
}

#[test]
fn revoked_account_does_not_claim_failed_cleanup_succeeded() {
    let message = revoked_account_status_message(Err(anyhow::anyhow!("permission denied")));
    assert!(message.contains("permission denied"));
    assert!(message.contains("could not be cleared"));
    assert!(message.contains("/account jcode logout"));
    assert!(!message.contains("Local credentials were cleared"));
}
