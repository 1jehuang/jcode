use super::*;

#[tokio::test]
async fn rewind_wire_requires_capability_and_correlates_modes_without_resetting_files_history() {
    let mut remote = RemoteConnection::dummy();
    let mut reader = BufReader::new(remote.take_dummy_peer().unwrap());
    assert!(!remote.supports_rewind_checkpoints());
    assert!(remote.list_rewind_checkpoints().await.is_err());
    assert!(
        remote
            .rewind_checkpoint("stable".into(), crate::protocol::RewindMode::FilesOnly)
            .await
            .is_err()
    );
    let mut line = String::new();
    assert!(
        tokio::time::timeout(Duration::from_millis(20), reader.read_line(&mut line))
            .await
            .is_err()
    );
    remote.note_server_capabilities(&["rewind_checkpoints".into()]);
    remote.note_server_capabilities(&[]);
    assert!(remote.supports_rewind_checkpoints());
    let id = remote.list_rewind_checkpoints().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&line).unwrap(),
        serde_json::json!({"type":"list_rewind_checkpoints","id":id})
    );
    let mut previous = id;
    for mode in [
        crate::protocol::RewindMode::FilesOnly,
        crate::protocol::RewindMode::ConversationOnly,
        crate::protocol::RewindMode::ConversationAndFiles,
    ] {
        remote.mark_history_loaded();
        let next = remote
            .rewind_checkpoint("immutable-session-target".into(), mode)
            .await
            .unwrap();
        assert!(next > previous);
        previous = next;
        assert_eq!(remote.has_loaded_history(), !mode.restores_conversation());
        line.clear();
        tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap(),
            serde_json::json!({"type":"rewind_checkpoint","id":next,"checkpoint_id":"immutable-session-target","mode":mode})
        );
    }
}
