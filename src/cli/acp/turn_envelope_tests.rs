//! Purpose: Preserve ACP mapping and request-waiter behavior for nested turn-event envelopes.
//! Invariants: Wrapped events map like legacy payloads and matching terminal events complete control requests.
//! Outbound module/file tree:
//! src/cli/acp/turn_envelope_tests.rs
//! ├── src/cli/acp/control.rs
//! ├── src/cli/acp/event_mapper.rs
//! ├── src/cli/acp/session_wire.rs
//! └── external: tokio [test]
use super::*;
use crate::protocol::TurnIdentity;

fn envelope(event: ServerEvent) -> ServerEvent {
    ServerEvent::TurnEvent {
        identity: TurnIdentity {
            runtime_generation: "runtime-test".into(),
            turn_id: 7,
        },
        event: Box::new(event),
    }
}

#[test]
fn mapper_preserves_explicit_wrapped_text_and_tool_events() {
    for event in [
        ServerEvent::TextDelta {
            text: "hello".into(),
        },
        ServerEvent::ToolStart {
            id: "tool-1".into(),
            name: "read".into(),
        },
    ] {
        // Each mapper mints its own messageId; compare everything else.
        let without_message_id = |mut updates: Vec<Value>| {
            for update in &mut updates {
                update.as_object_mut().unwrap().remove("messageId");
            }
            updates
        };
        let plain = without_message_id(
            EventMapper::new("session".into(), AcpProfile::Standard).map_event(event.clone()),
        );
        let wrapped = without_message_id(
            EventMapper::new("session".into(), AcpProfile::Standard)
                .map_event(envelope(envelope(event))),
        );
        assert!(!plain.is_empty());
        assert_eq!(wrapped, plain);
    }
}

#[tokio::test]
async fn reader_unwraps_terminal_events_before_request_waiters() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = DaemonSession::new("session".into(), reader, writer, 1);
    let (_, mut peer_writer) = peer.into_split();
    let event = envelope(envelope(ServerEvent::Done { id: 42 }));
    let mut json = serde_json::to_string(&event).unwrap();
    json.push('\n');
    peer_writer.write_all(json.as_bytes()).await.unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        wait_for_done(&session, 42),
    )
    .await
    .expect("wrapped Done must terminate request waiter")
    .unwrap();
}
