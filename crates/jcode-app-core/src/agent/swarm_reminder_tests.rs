use super::*;
use async_trait::async_trait;

#[derive(Clone)]
struct EffortProvider {
    effort: Option<String>,
}

#[async_trait]
impl Provider for EffortProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        anyhow::bail!("not used")
    }
    fn name(&self) -> &str {
        "test"
    }
    fn model(&self) -> String {
        "test-model".into()
    }
    fn reasoning_effort(&self) -> Option<String> {
        self.effort.clone()
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

async fn last_user_text(effort: Option<&str>, message: &str) -> String {
    let provider: Arc<dyn Provider> = Arc::new(EffortProvider {
        effort: effort.map(str::to_string),
    });
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);
    agent
        .append_user_context_message(message, Vec::new())
        .expect("append user message");
    agent
        .messages()
        .iter()
        .rev()
        .find(|m| m.role == Role::User)
        .and_then(|m| {
            m.content.iter().find_map(|block| match block {
                ContentBlock::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
        })
        .expect("user text")
}

#[tokio::test]
async fn jarvis_delegation_policy_only_changes_the_attached_root() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    crate::config::Config::work_mode_command(&["team"], &[]).unwrap();
    let provider: Arc<dyn Provider> = Arc::new(EffortProvider { effort: None });
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);
    let id = agent.session_id().to_owned();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let _guard = crate::tool::sdk::ConnectionGuard(id.clone());
    let swarm = |tools: Vec<ToolDefinition>| {
        tools
            .into_iter()
            .find(|tool| tool.name == "swarm")
            .unwrap()
            .description
    };
    let baseline = swarm(agent.tool_definitions_for_debug().await);
    assert!(baseline.contains("keep working yourself"));
    assert!(
        !agent
            .build_system_prompt_split(None)
            .static_part
            .contains("## Jarvis root coordination")
    );
    crate::tool::sdk::configure(
        &id,
        &id,
        crate::protocol::SessionToolConfig {
            system_prompt_append: Some("## Jarvis voice interaction\nSpeak briefly.".into()),
            custom: vec![crate::protocol::SessionToolDefinition {
                name: "speak".into(),
                description: "Speak".into(),
                parameters: serde_json::json!({"type":"object"}),
            }],
            ..Default::default()
        },
        tx,
    )
    .unwrap();
    let root = agent.build_system_prompt_split(None).static_part;
    for rule in [
        "only one sequential task",
        "do not also call `swarm spawn`",
        "do not dispatch workers",
        "Never delegate around an approval",
        "You own the result",
    ] {
        assert!(root.contains(rule), "missing {rule}");
    }
    let description = swarm(agent.tool_definitions_for_debug().await);
    assert!(description.contains("single-lane work"));
    assert!(!description.contains("keep working yourself"));
    agent.session.parent_id = Some("coordinator".into());
    assert_eq!(swarm(agent.tool_definitions_for_debug().await), baseline);
    assert!(
        !agent
            .build_system_prompt_split(None)
            .static_part
            .contains("## Jarvis root coordination")
    );
}

#[tokio::test]
async fn team_tool_snapshot_follows_work_mode() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider: Arc<dyn Provider> = Arc::new(EffortProvider { effort: None });
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider.clone(), registry);

    for (mode, expected_swarm) in [
        ("single", false),
        ("team", true),
        ("multi", false),
        ("team", true),
        ("single", false),
    ] {
        let (result, _) = crate::work_mode::runtime_command(
            agent.session_id(),
            provider.as_ref(),
            &[mode.to_owned()],
        )
        .await
        .unwrap();
        assert_eq!(result["settings"]["mode"], mode);
        assert_eq!(agent.work_mode_applies(), mode == "multi");

        let tools = agent.tool_definitions().await;
        assert_eq!(
            tools.iter().any(|tool| tool.name == "swarm"),
            expected_swarm,
            "cached swarm availability in {mode} mode"
        );
    }
}

#[tokio::test]
async fn swarm_effort_appends_reminder_to_user_message() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    crate::config::Config::work_mode_command(&["team"], &[]).unwrap();
    let text = last_user_text(Some("swarm"), "fix the parser").await;
    assert_eq!(
        text,
        "fix the parser\n\nUse swarms to get things done in parallel."
    );
}

#[tokio::test]
async fn swarm_effort_respects_work_mode() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for mode in ["single", "multi"] {
        crate::config::Config::work_mode_command(&[mode], &[]).unwrap();
        assert_eq!(
            last_user_text(Some("swarm"), "fix the parser").await,
            "fix the parser",
            "swarm reminder in {mode} mode"
        );
    }
}

#[tokio::test]
async fn non_swarm_effort_leaves_user_message_unchanged() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    crate::config::Config::work_mode_command(&["team"], &[]).unwrap();
    for effort in [None, Some("high"), Some("swarm-deep")] {
        assert_eq!(
            last_user_text(effort, "fix the parser").await,
            "fix the parser"
        );
    }
}

#[tokio::test]
async fn swarm_effort_does_not_touch_system_prompt() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider: Arc<dyn Provider> = Arc::new(EffortProvider {
        effort: Some("swarm".into()),
    });
    let registry = Registry::new(provider.clone()).await;
    let agent = Agent::new(provider, registry);
    let split = agent.build_system_prompt_split(None);
    let full = format!("{}{}", split.static_part, split.dynamic_part);
    assert!(!full.contains("Use swarms to get things done in parallel."));
    assert!(!full.contains("# Swarm Effort"));
    assert!(!full.contains("Deep Task Graph"));
}

#[tokio::test]
async fn run_once_path_also_appends_reminder() {
    let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    crate::config::Config::work_mode_command(&["team"], &[]).unwrap();
    let provider: Arc<dyn Provider> = Arc::new(EffortProvider {
        effort: Some("swarm".into()),
    });
    let registry = Registry::new(provider.clone()).await;
    let mut agent = Agent::new(provider, registry);
    // The provider errors on complete; we only care about the stored message.
    let _ = agent.run_once_capture("ship it").await;
    let text = agent
        .messages()
        .iter()
        .filter(|m| m.role == Role::User)
        .flat_map(|m| m.content.iter())
        .find_map(|block| match block {
            ContentBlock::Text { text, .. } if text.starts_with("ship it") => Some(text.clone()),
            _ => None,
        })
        .expect("user text");
    assert_eq!(
        text,
        "ship it\n\nUse swarms to get things done in parallel."
    );
}
