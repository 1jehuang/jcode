//! Only the model and the TUI audio queue are fakes. The client, hosted loop,
//! reverse worker, session policy, SDK callback and receipt are real.
use super::*;
use crate::protocol::{ServerEvent, SessionToolConfig};
use crate::tool::sdk;
use jcode_serverless::gateway::JarvisMode;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Default)]
struct Model(Arc<AtomicUsize>);

#[async_trait::async_trait]
impl Provider for Model {
    fn name(&self) -> &str {
        "jarvis-test"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }

    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let round = self.0.fetch_add(1, Ordering::SeqCst);
        let voice = round < 2;
        anyhow::ensure!(
            system.contains("existing base instructions"),
            "base prompt replaced"
        );
        anyhow::ensure!(
            system.contains("## Jarvis voice interaction") == voice,
            "wrong Jarvis prompt"
        );
        anyhow::ensure!(
            system.contains("## Jarvis root coordination") == voice,
            "wrong root policy"
        );
        anyhow::ensure!(!system.contains("## Always-listening variant"));
        anyhow::ensure!(
            tools.iter().any(|t| t.name == "speak") == voice,
            "wrong speech capability"
        );
        anyhow::ensure!(!tools.iter().any(|t| t.name == "screen_context"));
        let events = if round == 0 {
            vec![
                StreamEvent::ToolUseStart {
                    id: "speak-1".into(),
                    name: "speak".into(),
                },
                StreamEvent::ToolInputDelta(r#"{"text":"Ready!","intent":"Acknowledge"}"#.into()),
                StreamEvent::ToolUseEnd,
                StreamEvent::MessageEnd {
                    stop_reason: Some("tool_use".into()),
                },
            ]
        } else {
            if round == 1 {
                anyhow::ensure!(
                    serde_json::to_string(messages)?.contains("test queue receipt"),
                    "missing voice receipt"
                );
            }
            vec![
                StreamEvent::TextDelta("done".into()),
                StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
}

#[tokio::test]
async fn hosted_jarvis_calls_only_the_live_owner_and_disappears_when_disabled() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let storage = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let session = "jarvis-speech-owner";
    let owner = "jarvis-tui";
    let _guard = sdk::ConnectionGuard(owner.into());
    let model = Arc::new(Model::default());
    let (_gateway, provider, scoped) =
        live_worker(session, storage.path(), workspace.path(), model.clone()).await?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut config = SessionToolConfig::default();
    crate::jarvis_voice::add_speech(&mut config, JarvisMode::SpokenReplies);
    sdk::configure(session, owner, config, tx.clone())?;
    let send = async |text: &str| {
        let mut stream = provider
            .complete(
                &[Message::user(text)],
                &[],
                "existing base instructions",
                None,
            )
            .await?;
        let mut response = String::new();
        while let Some(event) = stream.next().await {
            match event? {
                StreamEvent::Error { message, .. } => anyhow::bail!(message),
                StreamEvent::TextDelta(text) => response.push_str(&text),
                _ => {}
            }
        }
        anyhow::ensure!(response.contains("done"), "{response:?}");
        Ok::<_, anyhow::Error>(())
    };
    let callback = async {
        let Some(ServerEvent::ToolCall {
            session_id,
            call_id,
            name,
            input,
        }) = rx.recv().await
        else {
            anyhow::bail!("expected speech callback")
        };
        assert_eq!(session_id, session);
        assert_eq!(name, "speak");
        assert_eq!(input["text"], "Ready!");
        assert!(sdk::complete("wrong-owner", session, &call_id, String::new(), None).is_err());
        sdk::complete(owner, session, &call_id, "test queue receipt".into(), None)
    };
    tokio::time::timeout(Duration::from_secs(20), async {
        tokio::try_join!(send("first"), callback)
    })
    .await??;
    assert!(sdk::config(&scoped).is_none());
    sdk::configure(session, owner, SessionToolConfig::default(), tx)?;
    tokio::time::timeout(Duration::from_secs(20), send("second")).await??;
    assert_eq!(model.0.load(Ordering::SeqCst), 3);
    assert!(rx.try_recv().is_err());
    crate::tool::remote_exec::unregister_session_worker(&scoped).await;
    Ok(())
}
