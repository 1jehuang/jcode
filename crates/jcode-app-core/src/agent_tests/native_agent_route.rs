use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Default)]
struct NativeAgentProvider {
    calls: AtomicUsize,
    cwd: Mutex<Option<std::path::PathBuf>>,
    fail: bool,
    antigravity: bool,
}

#[async_trait]
impl Provider for NativeAgentProvider {
    fn name(&self) -> &str {
        if self.antigravity {
            "Antigravity"
        } else {
            "native-agent-test"
        }
    }
    fn owns_agent_loop(&self) -> bool {
        true
    }
    fn set_working_dir(&self, dir: &std::path::Path) {
        *self.cwd.lock().unwrap() = Some(dir.to_owned());
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self::default())
    }
    async fn prewarm(&self, _: &[ToolDefinition], _: &str) {
        panic!("No inference prewarm for native agents");
    }
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(tools.is_empty());
        assert!(system.is_empty());
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, Role::User);
        assert!(
            matches!(&messages[0].content[0], ContentBlock::Text {text, ..} if text == "actual user task")
        );
        if self.fail {
            anyhow::bail!("connection reset after native tools may have executed");
        }
        Ok(Box::pin(futures::stream::iter([
            Ok(StreamEvent::TextDelta("Native agent answer".into())),
            // Even a provider limit must not cause an external harness continuation.
            Ok(StreamEvent::MessageEnd {
                stop_reason: Some("max_tokens".into()),
            }),
        ])))
    }
}

fn user_text(text: &str) -> Vec<ContentBlock> {
    vec![ContentBlock::Text {
        text: text.into(),
        cache_control: None,
    }]
}

#[tokio::test]
async fn creation_policy_rejects_native_agent_before_dispatch() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        let provider = Arc::new(NativeAgentProvider::default());
        let mut agent = Agent::new(provider.clone(), Registry::empty());
        agent.set_creation_tool_allowlist(vec![]).unwrap();
        agent.add_message(Role::User, user_text("actual user task"));
        let err = if streaming {
            agent
                .run_turn_streaming_mpsc(tokio_mpsc::unbounded_channel().0)
                .await
                .unwrap_err()
        } else {
            agent.run_turn(false).await.unwrap_err()
        };
        assert!(err.to_string().contains("Restricted sessions"), "{err}");
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn deny_list_rejects_a_provider_that_owns_the_agent_loop() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        let provider = Arc::new(NativeAgentProvider::default());
        let mut agent = Agent::new(provider.clone(), Registry::empty());
        agent.narrow_tools(None, &["bash".to_string()]).await;
        agent.add_message(Role::User, user_text("actual user task"));
        let err = if streaming {
            agent
                .run_turn_streaming_mpsc(tokio_mpsc::unbounded_channel().0)
                .await
                .unwrap_err()
        } else {
            agent.run_turn(false).await.unwrap_err()
        };
        assert!(err.to_string().contains("Restricted sessions"), "{err}");
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn unrestricted_session_passes_the_creation_policy_provider_guard() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider = Arc::new(NativeAgentProvider::default());
    let mut agent = Agent::new(provider, Registry::empty());
    agent.ensure_creation_policy_provider().unwrap();
    // An empty deny list restricts nothing.
    agent.narrow_tools(None, &[]).await;
    agent.ensure_creation_policy_provider().unwrap();
}

#[tokio::test]
async fn native_acp_agent_route_has_no_inference_prompt_or_tool_loop() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    for streaming in [false, true] {
        let provider = Arc::new(NativeAgentProvider::default());
        let mut agent = Agent::new(provider.clone(), Registry::empty());
        agent.set_working_dir(workspace.path().to_str().unwrap());
        agent.add_message(Role::User, user_text("old task"));
        agent.add_message(Role::Assistant, user_text("old answer"));
        agent.add_message(Role::User, user_text("actual user task"));
        agent.add_message_with_display_role(
            Role::User,
            user_text("synthetic background notice"),
            Some(StoredDisplayRole::BackgroundTask),
        );
        agent.add_message(
            Role::User,
            user_text("<system-reminder>internal harness context</system-reminder>"),
        );
        agent.prewarm_provider_idle().await;
        agent.prewarm_provider().await;
        if streaming {
            let (tx, _rx) = tokio_mpsc::unbounded_channel();
            agent.run_turn_streaming_mpsc(tx).await.unwrap();
        } else {
            assert_eq!(agent.run_turn(false).await.unwrap(), "Native agent answer");
        }
        // A background notice is not a fresh task and must not replay the prior one.
        agent.add_message_with_display_role(
            Role::User,
            user_text("background completion"),
            Some(StoredDisplayRole::BackgroundTask),
        );
        if streaming {
            let (tx, _rx) = tokio_mpsc::unbounded_channel();
            agent.run_turn_streaming_mpsc(tx).await.unwrap();
        } else {
            agent.run_turn(false).await.unwrap();
        }
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            provider.cwd.lock().unwrap().as_deref(),
            Some(workspace.path())
        );
    }
}

#[tokio::test]
async fn native_acp_agent_errors_do_not_replay_tasks() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        let provider = Arc::new(NativeAgentProvider {
            fail: true,
            ..Default::default()
        });
        let mut agent = Agent::new(provider.clone(), Registry::empty());
        agent.add_message(Role::User, user_text("actual user task"));
        let result = if streaming {
            let (tx, _rx) = tokio_mpsc::unbounded_channel();
            agent.run_turn_streaming_mpsc(tx).await
        } else {
            agent.run_turn(false).await.map(|_| ())
        };
        assert!(result.is_err());
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    }
}

#[derive(Default)]
struct ServerlessRelayProvider {
    overflow: bool,
    requests: Mutex<Vec<(Vec<Message>, String)>>,
}

#[async_trait]
impl Provider for ServerlessRelayProvider {
    fn name(&self) -> &str {
        "serverless"
    }
    fn owns_agent_loop(&self) -> bool {
        true
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self::default())
    }
    async fn prewarm(&self, _: &[ToolDefinition], _: &str) {
        panic!("serverless owns inference prewarming");
    }
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        assert!(tools.is_empty());
        self.requests
            .lock()
            .unwrap()
            .push((messages.to_vec(), system.to_string()));
        if self.overflow {
            anyhow::bail!(
                "turn failed (502 Bad Gateway): prompt is too long: 1514615 tokens > 1000000 maximum"
            );
        }
        Ok(Box::pin(futures::stream::iter([
            Ok(StreamEvent::TextDelta("relay final answer".into())),
            Ok(StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            }),
        ])))
    }
}

#[tokio::test]
async fn serverless_relay_checkpoints_usage_and_rejections_without_replay() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        for overflow in [false, true] {
            let provider = Arc::new(ServerlessRelayProvider {
                overflow,
                ..Default::default()
            });
            let mut agent = Agent::new(provider.clone(), Registry::empty());
            for _ in 0..20 {
                agent.add_message(Role::User, user_text("prior user"));
                agent.add_message(Role::Assistant, user_text("prior reply"));
            }
            agent.add_message(Role::User, user_text("latest task"));
            let before = agent.session.messages.len();
            if !overflow {
                agent
                    .registry
                    .compaction()
                    .write()
                    .await
                    .set_budget(1_000_000);
                agent.update_compaction_usage_from_stream(919_103, None, None);
            }
            let result = if streaming {
                let (tx, _rx) = tokio_mpsc::unbounded_channel();
                agent.run_turn_streaming_mpsc(tx).await
            } else {
                agent.run_turn(false).await.map(|_| ())
            };
            assert_eq!(result.is_err(), overflow);
            let requests = provider.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].0.len() < before, !overflow);
            assert!(agent.session.compaction.is_some());
            assert!(agent.session.messages.len() >= before);
            agent.add_message(Role::User, user_text("continue"));
            assert!(agent.native_agent_messages().len() < before);
        }
    }
}

#[tokio::test]
async fn serverless_relay_manual_compaction_does_not_execute_another_turn() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider = Arc::new(ServerlessRelayProvider::default());
    let mut agent = Agent::new(provider.clone(), Registry::empty());
    for _ in 0..20 {
        agent.add_message(Role::User, user_text("prior user"));
        agent.add_message(Role::Assistant, user_text("prior reply"));
    }
    let before = agent.session.messages.len();
    assert!(agent.request_manual_compaction().1);
    assert!(provider.requests.lock().unwrap().is_empty());
    assert_eq!(agent.session.messages.len(), before);
    assert!(agent.session.compaction.is_some());
    agent.add_message(Role::User, user_text("resume now"));
    let messages = agent.native_agent_messages();
    assert!(messages.len() < before);
    assert!(
        matches!(&messages.last().unwrap().content[0], ContentBlock::Text {text, ..} if text == "resume now")
    );
}

#[tokio::test]
async fn serverless_relay_does_not_announce_local_mcp_tools() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let registry = Registry::empty();
    register_fake_deferred_mcp_surface(&registry).await;
    registry
        .register(
            "mcp__local__private".into(),
            Arc::new(FakeMcpTool {
                name: "private".into(),
            }),
        )
        .await;
    let mut agent = Agent::new(Arc::new(ServerlessRelayProvider::default()), registry);
    let initial_messages = agent.session.messages.len();
    for mode in [
        crate::config::McpToolsMode::Auto,
        crate::config::McpToolsMode::OnDemand,
    ] {
        agent.mcp_tools_mode = mode;
        agent.announce_late_mcp_tools().await;
        assert!(agent.announced_mcp_tools.is_empty());
        assert_eq!(agent.session.messages.len(), initial_messages);
    }
}

#[tokio::test]
async fn serverless_relay_outer_agent_forwards_native_history_and_saved_system() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    for streaming in [false, true] {
        let provider = Arc::new(ServerlessRelayProvider::default());
        let mut agent = Agent::new(provider.clone(), Registry::empty());
        agent.set_system_prompt("saved relay system override");
        let original: Vec<Message> = serde_json::from_value(serde_json::json!([
            {"role":"user", "content":[{"type":"text", "text":"prior user"}]},
            {"role":"assistant", "content":[{"type":"tool_use", "id":"prior-read", "name":"read", "input":{"file_path":"image.png"}}]},
            {"role":"user", "content":[{"type":"tool_result", "tool_use_id":"prior-read", "content":"prior native tool output"}, {"type":"image", "media_type":"image/png", "data":"historical-image"}]},
            {"role":"assistant", "content":[{"type":"text", "text":"prior answer"}]},
            {"role":"user", "content":[{"type":"text", "text":"actual new task"}, {"type":"image", "media_type":"image/png", "data":"current-image"}]}
        ])).unwrap();
        for message in &original {
            agent.add_message(message.role.clone(), message.content.clone());
        }
        for step in 0..2 {
            if step == 1 {
                agent.add_message(Role::User, user_text("second relay task"));
            }
            if streaming {
                let (tx, _rx) = tokio_mpsc::unbounded_channel();
                agent.run_turn_streaming_mpsc(tx).await.unwrap();
            } else {
                assert_eq!(agent.run_turn(false).await.unwrap(), "relay final answer");
            }
            let requests = provider.requests.lock().unwrap();
            assert_eq!(requests.len(), step + 1);
            let (messages, system) = &requests[step];
            assert_eq!(system, "saved relay system override");
            assert!(
                messages.windows(original.len()).any(|window| {
                    window.iter().zip(&original).all(|(actual, expected)| {
                        actual.role == expected.role
                            && serde_json::to_value(&actual.content).unwrap()
                                == serde_json::to_value(&expected.content).unwrap()
                    })
                }),
                "outer native-agent routing dropped structured history"
            );
            if step == 1 {
                let json = serde_json::to_value(messages).unwrap().to_string();
                assert!(json.contains("relay final answer"));
                assert!(json.contains("second relay task"));
                assert!(json.contains("prior native tool output"));
                assert!(json.contains("historical-image"));
                assert!(json.contains("current-image"));
            }
        }
    }
}

#[tokio::test]
async fn antigravity_handoff_only_on_first_turn_after_a_provider_switch() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider = Arc::new(NativeAgentProvider {
        antigravity: true,
        ..Default::default()
    });
    let mut agent = Agent::new(provider, Registry::empty());
    agent.log_env_snapshot("old-provider");
    agent.session.env_snapshots.last_mut().unwrap().provider = "Gemini".into();
    agent.add_message(Role::Assistant, user_text("previous decision"));
    agent.add_message_with_display_role(
        Role::User,
        user_text("background secret"),
        Some(StoredDisplayRole::BackgroundTask),
    );
    agent.log_env_snapshot("set_route_selection");
    agent.add_message(Role::User, user_text("continue"));
    let messages = agent.native_agent_messages();
    assert!(
        matches!(&messages[0].content[0], ContentBlock::Text { text, .. } if text.contains("previous decision") && !text.contains("background secret"))
    );
    assert_eq!(messages[0].content.len(), 2);
    agent.add_message(Role::Assistant, user_text("native answer"));
    agent.add_message(Role::User, user_text("next"));
    assert_eq!(agent.native_agent_messages()[0].content.len(), 1);
}

fn native_text(message: &Message) -> Vec<String> {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn native_agent_first_task_carries_the_agent_persona() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider = Arc::new(NativeAgentProvider {
        antigravity: true,
        ..Default::default()
    });
    let mut agent = Agent::new(provider, Registry::empty());
    agent.add_persona_message(
        "<system-reminder>\n# Agent persona: reviewer\n\nBe strict.\n</system-reminder>",
    );
    agent.add_message(Role::User, user_text("actual user task"));
    let messages = agent.native_agent_messages();
    assert_eq!(messages.len(), 1);
    let texts = native_text(&messages[0]);
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert!(texts[0].contains("# Agent persona: reviewer"), "{texts:?}");
    assert_eq!(texts[1], "actual user task");
}

#[tokio::test]
async fn native_agent_first_task_carries_the_persona_built_for_a_worker() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider = Arc::new(NativeAgentProvider {
        antigravity: true,
        ..Default::default()
    });
    let definition = crate::agent_def::AgentDefinition {
        name: "reviewer".into(),
        description: "d".into(),
        persona: "Be strict.".into(),
        policy: Default::default(),
        origin: crate::agent_def::DefinitionOrigin::User,
        path: std::path::PathBuf::new(),
    };
    let mut agent = Agent::new(provider, Registry::empty());
    agent.add_persona_message(&crate::server::worker_persona_text(&definition));
    agent.add_message(Role::User, user_text("actual user task"));
    let texts = native_text(&agent.native_agent_messages()[0]);
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert!(texts[0].contains("# Agent persona: reviewer"), "{texts:?}");
    assert!(texts[0].contains("Be strict."), "{texts:?}");
    assert_eq!(texts[1], "actual user task");
}

#[tokio::test]
async fn native_agent_persona_is_not_repeated_after_the_first_turn() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider = Arc::new(NativeAgentProvider {
        antigravity: true,
        ..Default::default()
    });
    let mut agent = Agent::new(provider, Registry::empty());
    agent.add_persona_message(
        "<system-reminder>\n# Agent persona: reviewer\n\nBe strict.\n</system-reminder>",
    );
    agent.add_message(Role::User, user_text("actual user task"));
    agent.add_message(Role::Assistant, user_text("native answer"));
    agent.add_message(Role::User, user_text("next"));
    let messages = agent.native_agent_messages();
    assert_eq!(native_text(&messages[0]), ["next"]);
}

#[tokio::test]
async fn native_agent_task_is_unchanged_without_a_persona() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let provider = Arc::new(NativeAgentProvider {
        antigravity: true,
        ..Default::default()
    });
    let mut agent = Agent::new(provider, Registry::empty());
    agent.add_message(Role::User, user_text("actual user task"));
    let messages = agent.native_agent_messages();
    assert_eq!(messages.len(), 1);
    assert_eq!(native_text(&messages[0]), ["actual user task"]);
}
