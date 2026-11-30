//! Regression for local fork persistence through the real command helper.
//! Inbound tree: commands_review::clone_tests -> clone_session_for_prompt.
//! Outbound tree: replay App -> shared clone policy -> Session::save/load.
use super::*;

struct LiveEffortProvider;
#[async_trait::async_trait]
impl crate::provider::Provider for LiveEffortProvider {
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<crate::provider::EventStream> {
        anyhow::bail!("clone test must not call provider")
    }
    fn name(&self) -> &str {
        "mock"
    }
    fn reasoning_effort(&self) -> Option<String> {
        Some("xhigh".into())
    }
    fn fork(&self) -> std::sync::Arc<dyn crate::provider::Provider> {
        std::sync::Arc::new(Self)
    }
}

#[test]
fn local_fork_preserves_routing_limits_workers_and_fresh_identity() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let previous = std::env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", home.path());
    let result = std::panic::catch_unwind(|| {
        let mut parent = Session::create(None, None);
        parent.model = Some("future-model".into());
        parent.provider_key = Some("custom-provider".into());
        parent.route_api_method = Some("openai-compatible:custom-provider".into());
        parent.reasoning_effort = Some("high".into());
        parent.context_cap = Some(32000);
        parent.account_pins.insert(
            "openai".into(),
            crate::session::AccountPin::new("account-a", Some("identity-a".into())),
        );
        parent.account_failover = Some(false);
        parent.account_failover_home = parent.account_pins.clone();
        parent
            .agent_model_overrides
            .insert("review".into(), "inherit".into());
        parent.subagent_model = Some("worker-model".into());
        parent.provider_session_id = Some("source-upstream".into());
        parent.model_usage_turn_id = Some("source-turn".into());
        parent.add_message(
            Role::User,
            vec![ContentBlock::Text {
                text: "local history".into(),
                cache_control: None,
            }],
        );
        let mut app = App::new_for_replay_silent(parent.clone());
        app.session = parent.clone();
        app.provider = std::sync::Arc::new(LiveEffortProvider);
        app.autoreview_enabled = false;
        app.autojudge_enabled = true;
        let (child_id, _) = clone_session_for_prompt(&app).unwrap();
        let child = Session::load(&child_id).unwrap();
        assert_eq!(child.parent_id.as_deref(), Some(parent.id.as_str()));
        for key in [
            "model",
            "provider_key",
            "route_api_method",
            "context_cap",
            "account_pins",
            "account_failover",
            "agent_model_overrides",
            "subagent_model",
        ] {
            assert_eq!(
                serde_json::to_value(&child).unwrap().get(key),
                serde_json::to_value(&parent).unwrap().get(key),
                "local inherited {key}"
            );
        }
        assert_eq!(child.reasoning_effort.as_deref(), Some("xhigh"));
        assert_eq!(child.autoreview_enabled, Some(false));
        assert_eq!(child.autojudge_enabled, Some(true));
        assert_ne!(child.id, parent.id);
        assert!(child.provider_session_id.is_none());
        assert!(child.model_usage_turn_id.is_none());
        assert!(child.account_failover_home.is_empty());
        assert_eq!(child.messages[0].id, parent.messages[0].id);
        assert_eq!(child.messages.len(), parent.messages.len() + 1);
        assert_eq!(app.session.messages.len(), parent.messages.len());
    });
    match previous {
        Some(value) => crate::env::set_var("JCODE_HOME", value),
        None => crate::env::remove_var("JCODE_HOME"),
    }
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}
