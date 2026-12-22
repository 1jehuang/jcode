//! Exercise the same socket routes used by a desktop. Only explicit messages
//! may submit a prompt, never a reconnect or a continuity check.
use super::*;
use crate::serverless_client::{
    continuity::{
        seed_pending_for_test,
        tests::{FIRST, Fixture, SECOND, SID, blocked, snapshot},
    },
    conversation, unknown_turn_code, verified_history_refresh,
};
use crate::session::Session;
use tokio::time::timeout;

#[derive(Clone)]
enum Hosted {
    ReadOnly,
    Pending(mpsc::UnboundedSender<String>),
}

#[async_trait]
impl Provider for Hosted {
    fn name(&self) -> &str {
        "serverless"
    }
    fn owns_agent_loop(&self) -> bool {
        true
    }
    fn relays_remote_agent_activity(&self) -> bool {
        true
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
    async fn complete(
        &self,
        messages: &[Message],
        _: &[ToolDefinition],
        system: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let Self::Pending(requests) = self else {
            panic!("a reconnect must not submit another model request")
        };
        let (prompt, _) = conversation::prepare_turn(messages, system)?;
        requests.send(prompt)?;
        Ok(Box::pin(stream::pending()))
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

type Clients = Arc<RwLock<HashMap<String, ClientConnectionInfo>>>;

async fn subscribe(provider: Hosted, clients: Clients) -> TestConnection {
    let (task, reader, mut writer) = daemon_connections_with_state(
        provider,
        SessionAgents::default(),
        clients,
        Default::default(),
    )();
    send(
        &mut writer,
        json!({"type":"subscribe", "id":1, "target_session_id": SID,
        "client_instance_id":"desktop-fixture", "supports_turn_identity":true}),
    )
    .await;
    (task, reader, writer)
}

async fn attach(f: &Fixture, response: serde_json::Value) -> Result<TestConnection> {
    f.pending()?;
    let (task, mut reader, writer) = subscribe(Hosted::ReadOnly, Clients::default()).await;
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

async fn submit(
    reader: &mut Reader,
    writer: &mut crate::transport::WriteHalf,
    requests: &mut mpsc::UnboundedReceiver<String>,
    id: u64,
    prompt: &str,
) -> Result<crate::protocol::TurnIdentity> {
    assert!(requests.is_empty(), "unsolicited model request");
    send(writer, json!({"type":"message", "id":id, "content":prompt})).await;
    let started = loop {
        match turn_payload(receive(reader).await) {
            ServerEvent::TurnStarted { identity } => break identity,
            event @ ServerEvent::Error { .. } => panic!("unexpected {event:?}"),
            _ => (),
        }
    };
    let submitted = timeout(Duration::from_secs(10), requests.recv()).await?;
    assert_eq!(submitted.as_deref(), Some(prompt));
    Ok(started)
}

async fn cancel(reader: &mut Reader, writer: &mut crate::transport::WriteHalf, id: u64) {
    send(writer, json!({"type":"cancel", "id":id})).await;
    loop {
        match turn_payload(receive(reader).await) {
            ServerEvent::Interrupted => return,
            event @ (ServerEvent::Error { .. } | ServerEvent::TurnStarted { .. }) => {
                panic!("unexpected {event:?}")
            }
            _ => (),
        }
    }
}

const ORIGINAL: &str = "cancel this desktop turn";
const FRESH: &str = "new desktop request";

async fn pending_stream(
    clients: Clients,
) -> Result<(
    TestConnection,
    mpsc::UnboundedReceiver<String>,
    crate::protocol::TurnIdentity,
    String,
)> {
    let mut session = Session::create_with_id(SID.to_owned(), None, None);
    session.provider_key = Some("serverless".into());
    session.working_dir = Some(crate::storage::jcode_dir()?.display().to_string());
    session.save_prepared()?;

    let (tx, mut requests) = mpsc::unbounded_channel();
    let (task, mut reader, mut writer) = subscribe(Hosted::Pending(tx), clients).await;
    assert!(history(&mut reader).await.is_empty());
    let first = submit(&mut reader, &mut writer, &mut requests, 2, ORIGINAL).await?;
    // Model the pre-POST witness on the actual input row while its stream is open.
    let before = Session::load(SID)?;
    seed_pending_for_test(&before, FIRST)?;
    Ok((
        (task, reader, writer),
        requests,
        first,
        before.messages.last().unwrap().id.clone(),
    ))
}

#[tokio::test]
async fn cancel_then_exact_failure_admits_only_fresh_input_on_the_same_socket() -> Result<()> {
    let f = Fixture::new().await?;
    let ((task, mut reader, mut writer), mut requests, first, original_id) =
        pending_stream(Clients::default()).await?;

    // The GET may start at Cancel or on Message(4), but the new submission
    // must not reach the provider before the authenticated response.
    let failed = blocked("failed", Some(FIRST)).to_string();
    let second = timeout(Duration::from_secs(10), async {
        let follow_up = async {
            cancel(&mut reader, &mut writer, 3).await;
            submit(&mut reader, &mut writer, &mut requests, 4, FRESH).await
        };
        tokio::pin!(follow_up);
        tokio::select! {
            biased;
            served = f.respond("/continuity", "200 OK", &failed) => served?,
            early = &mut follow_up => panic!("follow-up before continuity check: {early:?}"),
        }
        follow_up.await
    })
    .await??;
    assert_eq!(second.runtime_generation, first.runtime_generation);
    assert!(second.turn_id > first.turn_id);

    cancel(&mut reader, &mut writer, 5).await;
    send(&mut writer, json!({"type":"get_history", "id":6})).await;
    assert_eq!(history(&mut reader).await, [ORIGINAL, FRESH]);
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    assert!(requests.is_empty(), "duplicate model request");
    let saved = Session::load(SID)?;
    let rows = saved.visible_conversation_messages();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, original_id);
    assert_ne!(rows[0].id, rows[1].id);
    assert_eq!(rows[0].content_preview(), ORIGINAL);
    assert_eq!(rows[1].content_preview(), FRESH);
    Ok(())
}

#[tokio::test]
async fn cancel_with_unknown_effect_keeps_new_input_out_of_history_and_releases_busy_flag()
-> Result<()> {
    let f = Fixture::new().await?;
    let clients = Clients::default();
    let ((task, mut reader, mut writer), requests, _, original_id) =
        pending_stream(clients.clone()).await?;
    cancel(&mut reader, &mut writer, 3).await;
    for id in [4, 5] {
        send(
            &mut writer,
            json!({"type":"message", "id":id, "content":FRESH}),
        )
        .await;
        if id == 4 {
            let body = blocked("unknown_outcome", Some(FIRST)).to_string();
            timeout(
                Duration::from_secs(5),
                f.respond("/continuity", "200 OK", &body),
            )
            .await??;
        }
        loop {
            match turn_payload(receive(&mut reader).await) {
                ServerEvent::Error {
                    id: reply, message, ..
                } => {
                    assert_eq!(id, reply);
                    assert!(message.starts_with("hosted turn outcome unknown:"));
                    break;
                }
                ServerEvent::TurnStarted { .. } => panic!("unverified request started a turn"),
                _ => (),
            }
        }
    }
    send(&mut writer, json!({"type":"get_history", "id":6})).await;
    assert_eq!(history(&mut reader).await, [ORIGINAL]);
    assert!(
        !clients
            .read()
            .await
            .values()
            .find(|c| c.session_id == SID)
            .unwrap()
            .is_processing
    );
    assert!(requests.is_empty());
    drop((reader, writer));
    timeout(Duration::from_secs(10), task).await???;
    let session = Session::load(SID)?;
    assert_eq!(session.messages.last().unwrap().id, original_id);
    assert!(crate::serverless_client::continuity::admit(&session, "serverless").is_err());
    Ok(())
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
    assert_eq!(Session::load(SID)?.messages.len(), 4);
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
    assert_eq!(Session::load(SID)?.messages.len(), 1);
    Ok(())
}
