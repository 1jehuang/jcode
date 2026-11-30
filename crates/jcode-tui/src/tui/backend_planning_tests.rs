//! Socket-level planning acknowledgements, unrelated FIFO replay and disconnect failure.
//! Inbound: backend_planning tests. Outbound: RemoteConnection wire transport and protocol events.
use super::*;

#[tokio::test]
async fn planning_ack_requires_matching_id_and_preserves_unrelated_fifo() {
    let mut remote = RemoteConnection::dummy();
    remote.set_session_id("planning-fixture".into());
    let peer = remote.take_dummy_peer().unwrap();
    let (reader, mut writer) = peer.into_split();
    let server = async move {
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let Request::SetPlanningMode { id, enabled } = serde_json::from_str(&line).unwrap() else {
            panic!("expected typed planning request")
        };
        assert!(enabled);
        for event in [
            ServerEvent::Done { id: id + 100 },
            ServerEvent::Done { id: id + 101 },
            ServerEvent::Done { id },
        ] {
            writer
                .write_all(format!("{}\n", serde_json::to_string(&event).unwrap()).as_bytes())
                .await
                .unwrap();
        }
    };
    let (result, ()) = tokio::join!(remote.set_planning_mode_and_wait(true), server);
    result.unwrap();
    assert!(matches!(
        remote.deferred_events.pop_front(),
        Some(ServerEvent::Done { id: 101 })
    ));
    assert!(matches!(
        remote.deferred_events.pop_front(),
        Some(ServerEvent::Done { id: 102 })
    ));
    assert!(remote.deferred_events.is_empty());
}

#[tokio::test]
async fn planning_disconnect_is_unknown_outcome_not_success() {
    let mut remote = RemoteConnection::dummy();
    remote.set_session_id("planning-disconnect".into());
    let peer = remote.take_dummy_peer().unwrap();
    let server = async move {
        let (reader, _writer) = peer.into_split();
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert!(matches!(
            serde_json::from_str::<Request>(&line).unwrap(),
            Request::SetPlanningMode { .. }
        ));
    };
    let (result, ()) = tokio::join!(remote.set_planning_mode_and_wait(true), server);
    assert!(result.unwrap_err().to_string().contains("unknown"));
}

#[tokio::test]
async fn planning_without_attachment_sends_no_request() {
    let mut remote = RemoteConnection::dummy();
    assert!(
        remote
            .set_planning_mode_and_wait(true)
            .await
            .unwrap_err()
            .to_string()
            .contains("attached session")
    );
}
