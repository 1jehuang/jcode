//! Exercise the same Subscribe, notification, GetHistory and RuntimeCommand
//! routes used by a desktop. The mock provider must never see a model request.
use super::*;
use crate::serverless_client::{
    continuity::tests::{FIRST, Fixture, SECOND, SID, blocked, snapshot},
    unknown_turn_code, verified_history_refresh,
};
use tokio::time::timeout;

#[derive(Clone)]
struct Hosted;

#[async_trait]
impl Provider for Hosted {
    fn name(&self) -> &str {
        "serverless"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self)
    }
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        panic!("a reconnect must not submit another model request")
    }
}

type Reader = BufReader<crate::transport::ReadHalf>;

async fn history(reader: &mut Reader) -> Vec<String> {
    loop {
        match receive(reader).await {
            ServerEvent::History {
                session_id,
                messages,
                was_interrupted,
                reload_recovery,
                ..
            } => {
                assert_eq!(session_id, SID);
                assert_ne!(was_interrupted, Some(true));
                assert!(reload_recovery.is_none());
                return messages.into_iter().map(|m| m.content).collect();
            }
            event @ (ServerEvent::Error { .. } | ServerEvent::TurnStarted { .. }) => {
                panic!("unexpected {event:?}")
            }
            _ => (),
        }
    }
}

async fn attach(f: &Fixture, response: serde_json::Value) -> Result<TestConnection> {
    f.pending()?;
    let (task, mut reader, mut writer) = daemon_connections_with_state(
        Hosted,
        SessionAgents::default(),
        Default::default(),
        Default::default(),
    )();
    send(
        &mut writer,
        json!({"type":"subscribe", "id":1, "target_session_id": SID,
        "client_instance_id":"desktop-fixture", "supports_turn_identity":true}),
    )
    .await;
    let response = response.to_string();
    let (served, rows) = timeout(Duration::from_secs(10), async {
        tokio::join!(
            f.respond("/continuity", "200 OK", &response),
            history(&mut reader)
        )
    })
    .await?;
    served?;
    assert_eq!(rows, ["private desktop input"]);
    Ok((task, reader, writer))
}

#[tokio::test]
async fn cold_attach_then_delayed_terminal_issues_a_verified_refresh_not_a_second_turn()
-> Result<()> {
    let f = Fixture::new().await?;
    let mut active = snapshot("active", &[]);
    active["active_turn_id"] = FIRST.into();
    let (task, mut reader, mut writer) = attach(&f, active).await?;
    let ready = snapshot("ready", &[(FIRST, false), (SECOND, true)]).to_string();
    timeout(
        Duration::from_secs(8),
        f.respond("/continuity", "200 OK", &ready),
    )
    .await??;
    loop {
        match receive(&mut reader).await {
            ServerEvent::Notification {
                notification_type:
                    crate::protocol::NotificationType::Message {
                        channel: Some(channel),
                        ..
                    },
                ..
            } if channel.starts_with("hosted-history/") => {
                let witness = channel
                    .strip_prefix(&format!("hosted-history/{SID}/"))
                    .unwrap();
                assert!(verified_history_refresh(SID, witness));
                break;
            }
            event @ (ServerEvent::Error { .. }
            | ServerEvent::TurnStarted { .. }
            | ServerEvent::History { .. }) => panic!("unexpected {event:?}"),
            _ => (),
        }
    }
    for id in 2..=3 {
        send(&mut writer, json!({"type":"get_history", "id":id})).await;
        assert_eq!(
            history(&mut reader).await,
            [
                "private desktop input",
                "same reply",
                "same prompt",
                "same reply"
            ]
        );
    }
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    assert_eq!(crate::session::Session::load(SID)?.messages.len(), 4);
    Ok(())
}

async fn control(reader: &mut Reader, id: u64) -> bool {
    loop {
        match receive(reader).await {
            ServerEvent::Error { id: reply, .. } if reply == id => return false,
            ServerEvent::RuntimeCommandResult {
                id: reply,
                command,
                data,
                ..
            } if reply == id => {
                assert_eq!(command, "acknowledge_turn");
                assert_eq!(data, json!({"acknowledged":true}));
                return true;
            }
            ServerEvent::TurnStarted { .. } => panic!("acknowledgement submitted a turn"),
            _ => (),
        }
    }
}

#[tokio::test]
async fn acknowledgement_rechecks_the_original_unknown_effect_and_is_single_use() -> Result<()> {
    let f = Fixture::new().await?;
    let unknown = blocked("unknown_outcome", Some(FIRST));
    let (task, mut reader, mut writer) = attach(&f, unknown.clone()).await?;
    let code = unknown_turn_code(SID).expect("confirmed terminal warning");
    let command = |id: u64, sid: &str, code: &str| json!({"type":"runtime_command", "id":id, "command":"acknowledge_turn", "args":[sid,code]});
    for (id, sid, attempt) in [(2, "session_other", code.as_str()), (3, SID, "wrong")] {
        send(&mut writer, command(id, sid, attempt)).await;
        assert!(!control(&mut reader, id).await);
        assert_eq!(unknown_turn_code(SID).as_ref(), Some(&code));
    }
    for (id, body, expected) in [
        (4, blocked("failed", Some(FIRST)), false),
        (5, unknown, true),
    ] {
        send(&mut writer, command(id, SID, &code)).await;
        timeout(
            Duration::from_secs(5),
            f.respond("/continuity", "200 OK", &body.to_string()),
        )
        .await??;
        assert_eq!(control(&mut reader, id).await, expected);
        assert_eq!(unknown_turn_code(SID).is_none(), expected);
    }
    send(&mut writer, command(6, SID, &code)).await;
    assert!(!control(&mut reader, 6).await);
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    assert_eq!(crate::session::Session::load(SID)?.messages.len(), 1);
    Ok(())
}
