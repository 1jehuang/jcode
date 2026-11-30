//! Daemon metadata receipts must reach the actual client event sender.
//! Inbound: client_actions::metadata_tests. Outbound: stripped saved Session -> Agent -> rename handler -> warning/rename/done events.
use super::*;
struct MetadataProvider;
#[async_trait::async_trait]
impl crate::provider::Provider for MetadataProvider {
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<crate::provider::EventStream> {
        anyhow::bail!("metadata test must not complete")
    }
    fn name(&self) -> &str {
        "mock"
    }
    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(Self)
    }
}
#[tokio::test]
async fn daemon_metadata_committed_warning_is_visible_and_does_not_report_rejection() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let mut source = Session::create(None, None);
    source.add_message(
        crate::message::Role::User,
        vec![crate::message::ContentBlock::Text {
            text: "x".repeat(1_100_000),
            cache_control: None,
        }],
    );
    source.save().unwrap();
    let stub = Session::load_startup_stub(&source.id).unwrap();
    let agent = Arc::new(Mutex::new(Agent::new_with_session(
        Arc::new(MetadataProvider),
        crate::tool::Registry::empty(),
        stub,
        None,
    )));
    let journal = crate::session::session_journal_path(&source.id).unwrap();
    let mut padding = vec![b' '; 530_000];
    padding.push(b'\n');
    std::fs::write(journal, padding).unwrap();
    let members = Arc::new(RwLock::new(HashMap::new()));
    let (tx, mut rx) = mpsc::unbounded_channel();
    handle_rename_session(
        77,
        Some("committed".into()),
        &agent,
        &source.id,
        &members,
        &tx,
    )
    .await;
    let events: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert!(events.iter().any(|event|matches!(event,ServerEvent::Notification{message,..} if message.contains("applied")&&message.contains("checkpoint"))));
    assert!(events.iter().any(|event|matches!(event,ServerEvent::SessionRenamed{title,..} if title.as_deref()==Some("committed"))));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, ServerEvent::Done { id: 77 }))
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ServerEvent::Error { .. }))
    );
    assert_eq!(
        Session::load(&source.id).unwrap().custom_title.as_deref(),
        Some("committed")
    );
}
