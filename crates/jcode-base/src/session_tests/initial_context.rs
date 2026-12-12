use super::*;
use anyhow::{Result, anyhow};

#[test]
fn initial_session_context_is_persisted_once_and_not_overwritten() {
    let mut session = Session::create_with_id(
        "session_context_test".to_string(),
        None,
        Some("Session context".to_string()),
    );

    assert!(session.ensure_initial_session_context_message());
    assert_eq!(session.messages.len(), 1);
    let first = session.messages[0].content_preview();
    assert!(first.contains("# Session Context"));
    assert!(first.contains("OS:"));
    assert_eq!(
        session.messages[0].display_role,
        Some(StoredDisplayRole::System)
    );

    assert!(!session.ensure_initial_session_context_message());
    assert_eq!(session.messages.len(), 1);

    session.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: "hello".to_string(),
            cache_control: None,
        }],
    );
    assert!(!session.ensure_initial_session_context_message());
    assert_eq!(session.messages.len(), 2);
}

#[test]
#[allow(clippy::redundant_closure_call)]
fn initial_session_context_preserves_explicitly_bound_cwd_when_inserted() -> Result<()> {
    let _env_lock = lock_env();
    let original_cwd = std::env::current_dir().map_err(|e| anyhow!(e))?;
    let first_dir = tempfile::Builder::new()
        .prefix("jcode-session-context-first-")
        .tempdir()
        .map_err(|e| anyhow!(e))?;
    let second_dir = tempfile::Builder::new()
        .prefix("jcode-session-context-second-")
        .tempdir()
        .map_err(|e| anyhow!(e))?;

    std::env::set_current_dir(first_dir.path()).map_err(|e| anyhow!(e))?;
    let mut session = Session::create_with_id(
        "session_context_cwd_refresh_test".to_string(),
        None,
        Some("Session context cwd refresh".to_string()),
    );
    assert_eq!(
        session.working_dir.as_deref(),
        Some(first_dir.path().to_str().unwrap())
    );

    std::env::set_current_dir(second_dir.path()).map_err(|e| anyhow!(e))?;
    let result: std::result::Result<(), anyhow::Error> = (|| {
        assert!(session.ensure_initial_session_context_message());
        let first = session.messages[0].content_preview();
        assert!(
            first.contains(&format!(
                "Working directory: {}",
                first_dir.path().display()
            )),
            "session context should preserve the bound cwd, got: {first}"
        );
        assert_eq!(
            session.working_dir.as_deref(),
            Some(first_dir.path().to_str().unwrap())
        );
        Ok(())
    })();
    std::env::set_current_dir(original_cwd).map_err(|e| anyhow!(e))?;
    result?;

    Ok(())
}

#[test]
#[allow(clippy::redundant_closure_call)]
fn initial_session_context_can_refresh_before_real_conversation() -> Result<()> {
    let _env_lock = lock_env();
    let original_cwd = std::env::current_dir().map_err(|e| anyhow!(e))?;
    let first_dir = tempfile::Builder::new()
        .prefix("jcode-session-context-stale-")
        .tempdir()
        .map_err(|e| anyhow!(e))?;
    let second_dir = tempfile::Builder::new()
        .prefix("jcode-session-context-real-")
        .tempdir()
        .map_err(|e| anyhow!(e))?;

    std::env::set_current_dir(first_dir.path()).map_err(|e| anyhow!(e))?;
    let result: std::result::Result<(), anyhow::Error> = (|| {
        let mut session = Session::create_with_id(
            "session_context_remote_cwd_refresh_test".to_string(),
            None,
            Some("Remote cwd refresh".to_string()),
        );
        assert!(session.ensure_initial_session_context_message());
        assert!(session.messages[0].content_preview().contains(&format!(
            "Working directory: {}",
            first_dir.path().display()
        )));

        session.working_dir = Some(second_dir.path().display().to_string());
        assert!(session.refresh_initial_session_context_message());
        let refreshed = session.messages[0].content_preview();
        assert!(
            refreshed.contains(&format!(
                "Working directory: {}",
                second_dir.path().display()
            )),
            "session context should refresh to subscribed cwd, got: {refreshed}"
        );
        assert!(!refreshed.contains(&format!(
            "Working directory: {}",
            first_dir.path().display()
        )));
        Ok(())
    })();
    std::env::set_current_dir(original_cwd).map_err(|e| anyhow!(e))?;
    result?;

    Ok(())
}

#[test]
#[allow(clippy::redundant_closure_call)]
fn initial_session_context_does_not_refresh_after_real_conversation() -> Result<()> {
    let _env_lock = lock_env();
    let original_cwd = std::env::current_dir().map_err(|e| anyhow!(e))?;
    let first_dir = tempfile::Builder::new()
        .prefix("jcode-session-context-original-")
        .tempdir()
        .map_err(|e| anyhow!(e))?;
    let second_dir = tempfile::Builder::new()
        .prefix("jcode-session-context-late-")
        .tempdir()
        .map_err(|e| anyhow!(e))?;

    std::env::set_current_dir(first_dir.path()).map_err(|e| anyhow!(e))?;
    let result: std::result::Result<(), anyhow::Error> = (|| {
        let mut session = Session::create_with_id(
            "session_context_late_cwd_refresh_test".to_string(),
            None,
            Some("Late cwd refresh".to_string()),
        );
        assert!(session.ensure_initial_session_context_message());
        session.add_message(
            Role::User,
            vec![ContentBlock::Text {
                text: "hello".to_string(),
                cache_control: None,
            }],
        );

        session.working_dir = Some(second_dir.path().display().to_string());
        assert!(!session.refresh_initial_session_context_message());
        let original = session.messages[0].content_preview();
        assert!(original.contains(&format!(
            "Working directory: {}",
            first_dir.path().display()
        )));
        assert!(!original.contains(&format!(
            "Working directory: {}",
            second_dir.path().display()
        )));
        Ok(())
    })();
    std::env::set_current_dir(original_cwd).map_err(|e| anyhow!(e))?;
    result?;

    Ok(())
}

#[test]
fn existing_non_empty_session_does_not_get_retroactive_session_context() {
    let mut session = Session::create_with_id(
        "session_context_existing_test".to_string(),
        None,
        Some("Existing".to_string()),
    );
    session.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: "already started".to_string(),
            cache_control: None,
        }],
    );

    assert!(!session.ensure_initial_session_context_message());
    assert_eq!(session.messages.len(), 1);
    assert!(
        !session.messages[0]
            .content_preview()
            .contains("# Session Context")
    );
}
