use super::*;
use anyhow::Result;

#[test]
fn client_instance_id_round_trips_through_snapshot_journal_and_startup_loaders() -> Result<()> {
    let _env_lock = lock_env();
    let home = tempfile::tempdir()?;
    let _home = EnvVarGuard::set("JCODE_HOME", home.path().as_os_str());
    let id = "session_client_instance_id_persist_test";
    let mut session = Session::create_with_id(id.into(), None, Some("acp origin".into()));
    session.client_instance_id = Some("acp".into());
    session.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: "x".repeat(2 * 1024 * 1024),
            cache_control: None,
        }],
    );
    session.save()?;
    let assert_loaders = |origin: Option<&str>| -> Result<()> {
        assert_eq!(Session::load(id)?.client_instance_id.as_deref(), origin);
        assert_eq!(
            Session::load_startup_stub(id)?
                .client_instance_id
                .as_deref(),
            origin
        );
        assert_eq!(
            Session::load_for_remote_startup(id)?
                .client_instance_id
                .as_deref(),
            origin
        );
        Ok(())
    };
    assert_loaders(Some("acp"))?;
    // Force a journal entry carrying a marker NEWER than the snapshot's.
    // If journal replay (apply_journal_meta) ever stops restoring the field,
    // loaders fall back to the stale snapshot value and this catches it.
    session.client_instance_id = Some("acp-relabel".into());
    session.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: "journal append".into(),
            cache_control: None,
        }],
    );
    session.save()?;
    assert_loaders(Some("acp-relabel"))?;
    assert!(session_journal_path(id)?.exists());
    let journal_raw = std::fs::read_to_string(session_journal_path(id)?)?;
    assert!(journal_raw.contains("\"client_instance_id\":\"acp-relabel\""));
    Ok(())
}

#[test]
fn client_instance_id_missing_is_backward_compatible_and_none_stays_byte_clean() -> Result<()> {
    let session = Session::create_with_id("session_client_instance_id_legacy".into(), None, None);
    let value = serde_json::to_value(&session)?;
    assert!(value.get("client_instance_id").is_none());
    assert_eq!(
        serde_json::from_value::<Session>(value.clone())?.client_instance_id,
        None
    );
    let stub = serde_json::from_value::<SessionStartupStub>(value.clone())?;
    assert_eq!(
        Session::session_from_startup_stub(stub).client_instance_id,
        None
    );
    let snapshot = serde_json::from_value::<RemoteStartupSessionSnapshot>(value)?;
    assert_eq!(
        Session::session_from_remote_startup_snapshot(snapshot).client_instance_id,
        None
    );
    let mut meta = serde_json::to_value(session.journal_meta())?;
    meta.as_object_mut().unwrap().remove("client_instance_id");
    assert_eq!(
        serde_json::from_value::<SessionJournalMeta>(meta)?.client_instance_id,
        None
    );
    Ok(())
}
