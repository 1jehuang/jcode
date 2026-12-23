//! A live computer can still be waiting for proof of an earlier hosted turn.
use super::*;
use crate::mobile_sync::{self, MobileSyncState};
use crate::serverless_client::{
    continuity::tests::{FIRST, Fixture as Gateway, SECOND, SID, blocked, snapshot},
    unknown_turn_code, verified_history_refresh,
};
use crate::session::{Session, StoredDisplayRole};

const FRESH: &str = "new message from phone";

#[derive(Clone, Default)]
struct Hosted(Arc<StdMutex<Vec<Message>>>);

#[async_trait]
impl Provider for Hosted {
    fn name(&self) -> &str {
        "serverless"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }

    async fn complete(
        &self,
        messages: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        self.0
            .lock()
            .unwrap()
            .push(messages.last().unwrap().clone());
        Ok(Box::pin(tokio_stream::iter([
            Ok(StreamEvent::TextDelta("done".into())),
            Ok(StreamEvent::MessageEnd { stop_reason: None }),
        ])))
    }
}

async fn setup() -> Result<(Gateway, Fixture<Hosted>)> {
    let gateway = Gateway::new().await?;
    mobile_sync::save_state(&MobileSyncState {
        enabled: true,
        ..Default::default()
    })?;
    let mut session = gateway.pending()?;
    session.add_message_with_display_role(
        Role::User,
        Message::user("machine notification").content,
        Some(StoredDisplayRole::BackgroundTask),
    );
    session.save()?;
    let provider = Arc::new(Hosted::default());
    let registry = Registry::new(provider.clone()).await;
    let agent = Agent::new_with_session(provider.clone(), registry, session, None);
    let f = fixture_for_agent(provider, Arc::new(Mutex::new(agent))).await;
    Ok((gateway, f))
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
    assert!(f.provider.0.lock().unwrap().is_empty());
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
    assert!(f.provider.0.lock().unwrap().is_empty());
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
        assert!(f.provider.0.lock().unwrap().is_empty());
        assert!(!transcript(&f.agent).await.contains(FRESH));
    }
    deliver(&gateway, &f, blocked("failed", Some(FIRST))).await?;
    let events = until_done(&mut f.events).await;
    assert_eq!(
        events
            .iter()
            .filter(|ev| matches!(ev, ServerEvent::PeerUserMessage {content} if content == FRESH))
            .count(),
        1
    );
    assert_eq!(transcript(&f.agent).await.matches(FRESH).count(), 1);
    let calls = f.provider.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].content.as_slice(),
        Message::user(FRESH).content.as_slice()
    );
    Ok(())
}
