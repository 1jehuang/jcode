//! Actual Agent metadata failure/retry checks.
//! Inbound: agent::provider::metadata_tests. Outbound: Agent wrappers -> Session transaction -> isolated storage.
use super::*;
struct MetadataProvider;
#[async_trait::async_trait]
impl Provider for MetadataProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        anyhow::bail!("metadata test must not complete")
    }
    fn name(&self) -> &str {
        "mock"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self)
    }
}
#[test]
fn agent_metadata_failure_restores_fields_and_environment_then_retry_succeeds() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let mut agent = Agent::new(Arc::new(MetadataProvider), Registry::empty());
    agent.session.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: "original".into(),
            cache_control: None,
        }],
    );
    agent.session.save().unwrap();
    let path = crate::session::session_path(agent.session_id()).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let env = serde_json::to_value(&agent.session.env_snapshots).unwrap();
    assert!(
        agent
            .set_session_saved(true, Some("phantom".into()))
            .is_err()
    );
    assert!(agent.rename_session_title(Some("phantom".into())).is_err());
    assert!(!agent.session.saved);
    assert!(agent.session.custom_title.is_none());
    assert_eq!(
        serde_json::to_value(&agent.session.env_snapshots).unwrap(),
        env
    );
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, bytes).unwrap();
    agent.rename_session_title(Some("real".into())).unwrap();
    assert_eq!(
        crate::session::Session::load(agent.session_id())
            .unwrap()
            .custom_title
            .as_deref(),
        Some("real")
    );
}
