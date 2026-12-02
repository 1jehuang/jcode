// Purpose: Test that native ACP agent routes bypass inference prompts and the tool loop and never replay failed tasks.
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
}

#[async_trait]
impl Provider for NativeAgentProvider {
    fn name(&self) -> &str {
        "native-agent-test"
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
