use super::*;
use crate::message::{ContentBlock, Message, StreamEvent, ToolDefinition};
use crate::provider::EventStream;
use crate::tool::{ToolContext, ToolExecutionMode};
use jcode_serverless::SecretString;
use jcode_serverless::auth_proxy::GRANT_HEADER;
use serde_json::json;
use tokio::sync::Barrier;

fn call(id: &str) -> ToolContext {
    ToolContext {
        session_id: id.into(),
        message_id: "search".into(),
        tool_call_id: uuid::Uuid::new_v4().to_string(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: ToolExecutionMode::AgentTurn,
    }
}

#[tokio::test]
async fn session_search_clones_and_compound_calls_keep_the_original_authority() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let storage = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("search-fixture"));
    let ctx = TenantContext::hosted(
        TenantId::remote("owner")?,
        storage.path(),
        "unused",
        &signer,
        "test",
        60,
    )?;
    let provider: Arc<dyn Provider> = Arc::new(SearchProvider {
        tenant: "owner".into(),
        searches: Arc::new(Barrier::new(1)),
    });
    let input = json!({
        "query":"marigold", "context_after":1, "include_external":true,
        "include_system":true, "include_tools":true, "exhaustive":true,
        "tenant_id":"foreign", "session_id":"foreign::current"
    });
    let registry = serverless_registry(provider.clone()).await;
    let owner = "owner::current";
    let name = "session_search";
    assert!(!registry.tool_names().await.iter().any(|n| n == name));
    let local = Registry::new(provider.clone()).await;
    assert!(local.tool_names().await.iter().any(|n| n == name));
    assert!(
        local
            .execute(name, input.clone(), call(owner))
            .await
            .unwrap_err()
            .to_string()
            .contains("not bound")
    );
    let denied: TurnRequest = serde_json::from_value(json!({
        "prompt":"test", "context":{"tool_scope":{"except":[name]}}
    }))?;
    let denied = tool_scope::for_turn(provider, &denied).await?;
    denied.bind_hosted_session_search(&ctx, "current").await?;
    assert!(
        denied
            .execute(name, input.clone(), call(owner))
            .await
            .is_err()
    );

    registry.bind_hosted_session_search(&ctx, "current").await?;
    let shared = registry.clone();
    let batch = json!({"tool_calls":[{"tool":name, "parameters":input}]});
    let ask = async |id: &str| -> Result<String> {
        Ok(shared
            .execute("batch", batch.clone(), call(id))
            .await?
            .output)
    };
    crate::todo::save_plan(
        "previous",
        &crate::todo::TodoPlan {
            title: Some("marigold host-title".into()),
            ..Default::default()
        },
    )?;
    let store = ctx.store();
    store.write_scoped(
        "sessions/current.json",
        br#"{"turns":[{"prompt":"marigold current-hit","response":"ok"}]}"#,
    )?;
    assert!(ask(owner).await?.contains("No results"));
    store.write_scoped(
        "sessions/previous.json",
        br#"{
        "turns":[{"prompt":"marigold owned-hit","response":"context-hit DB_PASSWORD=hidden-value"}],
        "context":{"system":"marigold hidden-system","history":["marigold hidden-tool"]}
    }"#,
    )?;
    let before = ask(owner).await?;
    for expected in [
        "owned-hit",
        "context-hit",
        "[REDACTED_SECRET]",
        "0 external sessions",
    ] {
        assert!(before.contains(expected), "missing {expected}: {before}");
    }
    for hidden in ["host-title", "hidden-", "current-hit", "foreign::"] {
        assert!(!before.contains(hidden), "{before}");
    }
    let peer =
        jcode_serverless::TenantStore::for_tenant(storage.path(), TenantId::remote("foreign")?)?;
    for id in ["previous", "other", "current"] {
        peer.write_scoped(
            format!("sessions/{id}.json"),
            br#"{"turns":[{"prompt":"marigold foreign-hit","response":"different"}]}"#,
        )?;
    }
    assert_eq!(before, ask(owner).await?);
    for id in ["foreign::current", "owner::another", "local"] {
        let rejected = ask(id).await?;
        assert!(
            rejected.contains("unavailable for this session"),
            "{rejected}"
        );
        assert!(!rejected.contains("owned-hit"));
    }
    let current = registry
        .execute(
            name,
            json!({"query":"marigold", "include_current":true}),
            call(owner),
        )
        .await?;
    assert!(current.output.contains("current-hit"));
    assert!(!current.output.contains("foreign-hit"));
    let external = registry
        .execute(
            name,
            json!({"query":"marigold", "source":"codex"}),
            call(owner),
        )
        .await?;
    assert!(external.output.contains("No results"));
    Ok(())
}

#[derive(Clone)]
struct SearchProvider {
    tenant: String,
    searches: Arc<Barrier>,
}

#[async_trait::async_trait]
impl Provider for SearchProvider {
    fn name(&self) -> &str {
        "mock-hosted-search"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }

    async fn complete(
        &self,
        messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume: Option<&str>,
    ) -> Result<EventStream> {
        // Seed the old turn, then echo only the real tool receipt on the search turn.
        let reply = messages
            .iter()
            .rev()
            .flat_map(|m| &m.content)
            .find_map(|block| match block {
                ContentBlock::Text { text, .. } if text.contains("-seed-question") => {
                    Some(format!("quartzneedle {}-answer", self.tenant))
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } if tool_use_id == "recall" => Some(content.clone()),
                _ => None,
            });
        let events = if let Some(reply) = reply {
            vec![
                StreamEvent::TextDelta(reply),
                StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                },
            ]
        } else {
            // Both authenticated turns must be live before either can search.
            self.searches.wait().await;
            vec![
                StreamEvent::ToolUseStart {
                    id: "recall".into(),
                    name: "session_search".into(),
                },
                StreamEvent::ToolInputDelta(
                    json!({
                        "intent": "Recall the previous answer and its question",
                        "query": "quartzneedle", "role": "assistant", "context_before": 1,
                        "exhaustive": true, "include_external": true
                    })
                    .to_string(),
                ),
                StreamEvent::ToolUseEnd,
                StreamEvent::MessageEnd {
                    stop_reason: Some("tool_use".into()),
                },
            ]
        };
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
}

#[tokio::test]
async fn gateway_session_search_isolates_concurrent_tenants_with_shared_ids() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let storage = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("hosted-search-test"));
    let a = signer.issue(&TenantId::remote("search-amber")?, "anthropic", 60);
    let b = signer.issue(&TenantId::remote("search-indigo")?, "anthropic", 60);
    let searches = Arc::new(Barrier::new(2));
    let gateway = start_agent_gateway(
        "127.0.0.1:0".parse()?,
        storage.path().to_owned(),
        "http://127.0.0.1:1".into(),
        signer,
        Arc::new(move |ctx, _| {
            Ok(Arc::new(SearchProvider {
                tenant: ctx.tenant_id().as_key().to_owned(),
                searches: searches.clone(),
            }))
        }),
    )
    .await?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(15))
        .build()?;
    let base = format!("http://{}/v1/sessions", gateway.addr());
    let turn = async |grant: &str, session: &str, prompt: &str| -> Result<String> {
        let response = client
            .post(format!("{base}/{session}/turn"))
            .header(GRANT_HEADER, grant)
            .json(&json!({"provider": "anthropic", "prompt": prompt}))
            .send()
            .await?;
        let status = response.status();
        let body = response.text().await?;
        anyhow::ensure!(status.is_success(), "{status}: {body}");
        Ok(serde_json::from_str::<TurnResult>(&body)?.response)
    };

    for (grant, tenant) in [(&a, "search-amber"), (&b, "search-indigo")] {
        let prompt = format!("{tenant}-seed-question");
        assert_eq!(
            turn(grant.expose(), "shared-past", &prompt).await?,
            format!("quartzneedle {tenant}-answer")
        );
    }
    let (amber, indigo) = tokio::try_join!(
        turn(a.expose(), "shared-current", "Recall the note"),
        turn(b.expose(), "shared-current", "Recall the note"),
    )?;
    for (receipt, own, other) in [
        (amber, "search-amber", "search-indigo"),
        (indigo, "search-indigo", "search-amber"),
    ] {
        let (hit, context) = receipt
            .split_once("Context:")
            .with_context(|| format!("Missing prompt context: {receipt}"))?;
        for expected in [
            "Found 1 result",
            "0 external sessions",
            "Session ID: `shared-past`",
            &format!("quartzneedle {own}-answer"),
        ] {
            assert!(hit.contains(expected), "missing {expected}: {receipt}");
        }
        assert!(
            context.contains(&format!("{own}-seed-question")),
            "{receipt}"
        );
        assert!(!receipt.contains(other), "{receipt}");
    }
    Ok(())
}
