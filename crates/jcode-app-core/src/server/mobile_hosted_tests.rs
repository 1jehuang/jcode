//! A live computer can still be waiting for proof of an earlier hosted turn.
use super::*;
use crate::mobile_sync::{self, MobileSyncState};
use crate::serverless_client::{
    ServerlessGatewayProvider as Hosted,
    continuity::tests::{
        FIRST, Fixture as Gateway, GRANT, SECOND, SID, add_tool_round, blocked, snapshot,
    },
    unknown_turn_code, verified_history_refresh,
};
use crate::session::{Session, StoredDisplayRole};
use jcode_serverless::auth_proxy::GRANT_HEADER;
use jcode_serverless::gateway::{CAP_NATIVE_CONTINUITY_V1, CAP_TURN_STREAM_V1, TURN_ID_HEADER};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const FRESH: &str = "new message from phone";

async fn setup() -> Result<(Gateway, Fixture<Hosted>)> {
    let gateway = Gateway::new().await?;
    mobile_sync::save_state(&MobileSyncState {
        enabled: true,
        ..Default::default()
    })?;
    let mut session = gateway.pending()?;
    add_tool_round(&mut session, "earlier");
    session.add_message_with_display_role(
        Role::User,
        Message::user("machine notification").content,
        Some(StoredDisplayRole::BackgroundTask),
    );
    add_tool_round(&mut session, "later");
    session.save()?;
    let provider = Arc::new(Hosted::from_env()?);
    let agent = Agent::new_with_session(provider.clone(), Registry::empty(), session, None);
    let f = fixture_for_agent(provider, Arc::new(Mutex::new(agent))).await;
    Ok((gateway, f))
}

async fn no_request(gateway: &Gateway) {
    assert!(
        timeout(Duration::from_millis(50), gateway.request())
            .await
            .is_err()
    );
}

// Drive the normal worker, preflight and POST. Only this one fresh turn gets
// a response. An inference stub cannot produce the required hosted reply ID.
async fn fresh_turn(gateway: &Gateway) -> Result<String> {
    let (mut worker, request) = gateway.request().await?;
    assert!(request.starts_with(&format!("POST /v1/sessions/{SID}/worker ")));
    worker.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n").await?;
    let (mut health, request) = gateway.request().await?;
    assert!(request.starts_with("GET /health "));
    let caps = serde_json::json!({"capabilities":[
        "turn_context.v1", "turns.cancel.v1", "exact_route.v1", "turn_controls.v1",
        CAP_NATIVE_CONTINUITY_V1, CAP_TURN_STREAM_V1,
    ]})
    .to_string();
    health.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{caps}", caps.len()).as_bytes()).await?;
    let (mut socket, headers) = gateway.request().await?;
    assert!(headers.starts_with(&format!("POST /v1/sessions/{SID}/turn ")));
    let header = |name: &str| {
        headers
            .lines()
            .filter_map(|s| s.split_once(": "))
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .unwrap()
            .1
    };
    assert_eq!(header(GRANT_HEADER), GRANT);
    let id = header(TURN_ID_HEADER);
    assert_ne!(id, FIRST);
    let mut body = vec![0; header("content-length").parse()?];
    socket.read_exact(&mut body).await?;
    let turn: serde_json::Value = serde_json::from_slice(&body)?;
    assert_eq!(turn["prompt"], FRESH);
    let reply = r#"{"response":"phone answer"}"#;
    socket.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).as_bytes()).await?;
    Ok(id.to_owned())
}

async fn deliver(
    gateway: &Gateway,
    f: &Fixture<Hosted>,
    response: serde_json::Value,
) -> Result<()> {
    let body = response.to_string();
    let (served, delivered) = timeout(Duration::from_secs(3), async {
        tokio::join!(
            gateway.respond("/continuity", "200 OK", &body),
            f.host.deliver(SID, FRESH)
        )
    })
    .await
    .expect("a receipt check, not four seconds of polling an idle lock");
    served?;
    delivered
}

fn refresh(events: &mut mpsc::UnboundedReceiver<ServerEvent>) -> String {
    let ServerEvent::Notification {
        notification_type:
            NotificationType::Message {
                channel: Some(channel),
                ..
            },
        message,
        ..
    } = events.try_recv().expect("refresh the attached computer")
    else {
        panic!("expected a history hint, not a new turn")
    };
    let witness = channel
        .strip_prefix(&format!("hosted-history/{SID}/"))
        .unwrap();
    assert!(verified_history_refresh(SID, witness));
    assert!(events.is_empty());
    message
}

#[tokio::test]
async fn lost_tool_receipt_prompts_local_review_without_exporting_the_challenge() -> Result<()> {
    let (gateway, mut f) = setup().await?;
    let before = transcript(&f.agent).await;
    let error = deliver(&gateway, &f, blocked("unknown_outcome", Some(FIRST)))
        .await
        .unwrap_err();
    let phone = format!("{error:#}");
    let code = unknown_turn_code(SID).expect("the original desktop can now review this turn");
    assert!(
        phone.contains("tool") && phone.contains("computer"),
        "{phone}"
    );
    assert!(!phone.contains("try again"));
    for text in [phone, refresh(&mut f.events)] {
        for private in [
            &code[..],
            SID,
            FIRST,
            FRESH,
            "private desktop input",
            "127.0.0.1",
        ] {
            assert!(!text.contains(private), "leaked {private}");
        }
    }
    assert!(f.agent.lock().await.claim_server_turn().is_err());
    assert_eq!(transcript(&f.agent).await, before);
    assert!(
        f.agent
            .lock()
            .await
            .soft_interrupt_queue()
            .lock()
            .unwrap()
            .is_empty()
    );
    no_request(&gateway).await;
    Ok(())
}

#[tokio::test]
async fn late_reply_is_restored_once_and_phone_input_is_held_for_review() -> Result<()> {
    let (gateway, mut f) = setup().await?;
    let error = deliver(&gateway, &f, snapshot("ready", &[(FIRST, false)]))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("reply"), "{error}");
    refresh(&mut f.events);
    no_request(&gateway).await;
    let saved = format!("{:?}", Session::load(SID)?.messages);
    assert_eq!(saved.matches("same reply").count(), 1);
    assert!(!saved.contains(FRESH));
    assert!(f.agent.lock().await.claim_server_turn().is_ok());
    Ok(())
}

#[tokio::test]
async fn only_a_confirmed_failure_of_the_pending_turn_allows_fresh_phone_input() -> Result<()> {
    let (gateway, mut f) = setup().await?;
    let mut active = snapshot("active", &[]);
    active["active_turn_id"] = FIRST.into();
    for response in [
        blocked("failed", Some(SECOND)),
        blocked("unknown_outcome", Some(SECOND)),
        blocked("interrupted", None),
        active,
    ] {
        let error = deliver(&gateway, &f, response).await.unwrap_err();
        assert!(error.to_string().contains("Not sent"), "{error}");
        assert!(f.agent.lock().await.claim_server_turn().is_err());
        assert!(unknown_turn_code(SID).is_none());
        no_request(&gateway).await;
        assert!(!transcript(&f.agent).await.contains(FRESH));
    }
    deliver(&gateway, &f, blocked("failed", Some(FIRST))).await?;
    let id = timeout(Duration::from_secs(5), fresh_turn(&gateway)).await??;
    let events = until_done(&mut f.events).await;
    assert_eq!(
        events
            .iter()
            .filter(|ev| matches!(ev, ServerEvent::PeerUserMessage {content} if content == FRESH))
            .count(),
        1
    );
    assert_eq!(transcript(&f.agent).await.matches(FRESH).count(), 1);
    let saved = Session::load(SID)?;
    assert_eq!(
        saved.messages.last().unwrap().id,
        format!("message_hosted_{id}_reply")
    );
    no_request(&gateway).await;
    Ok(())
}
