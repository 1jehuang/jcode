use super::*;
use crate::message::{Message, StreamEvent, ToolDefinition};
use crate::provider::EventStream;
use async_trait::async_trait;
use futures::stream;
use jcode_serverless::SecretString;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const PRIMARY_SECRET: &str = "sk-primary-regression-secret";
const OPENAI_DEFAULT_REQUEST: &str = "sk-primary-regression-secret|model|gpt-6.3-astra";
pub(super) const ALTERNATE_SECRET: &str = "sk-alternate-regression-secret";
const TEST_GRANT: &str = "tenant-grant-regression-secret";

#[tokio::test]
async fn verified_account_allowance_syncs_upgrade_and_removes_stale_override() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let root = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    crate::env::set_var(
        crate::subscription_catalog::JCODE_API_BASE_ENV,
        format!("http://{}/v1", listener.local_addr().unwrap()),
    );
    let server = tokio::spawn(async move {
        for allowance in [Some(360000_u64), None] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 8192];
            let n = socket.read(&mut request).await.unwrap();
            assert!(
                std::str::from_utf8(&request[..n])
                    .unwrap()
                    .starts_with("GET /v1/me ")
            );
            let mut body = serde_json::json!({
                "account_id": "account-test", "email": "test@example.com",
                "tier": "none", "status": "active"
            });
            if let Some(seconds) = allowance {
                body["tier"] = "plus".into();
                body["serverless"] = serde_json::json!({"limit_seconds": seconds});
            }
            let body = body.to_string();
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        }
    });
    let verifier = account_verifier_with_storage(Some(root.path().to_owned()));
    let tenant = verifier("account-test-token".into()).await.unwrap();
    let store = jcode_serverless::TenantStore::for_tenant(root.path(), tenant).unwrap();
    let path = store
        .root()
        .join("serverless-usage/verified_allowance.json");
    let allowance: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(allowance["limit_seconds"], 360000);
    assert_eq!(allowance["plan"], "plus");
    assert_eq!(allowance["active"], true);
    verifier("account-test-token".into()).await.unwrap();
    let updated: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(
        updated,
        serde_json::json!({"limit_seconds":null,"active":true,"plan":"none","account_created_at_unix_s":null})
    );
    server.await.unwrap();
}

#[test]
fn byok_cooldown_matches_local_default_and_preserves_precise_retry_hint() {
    assert_eq!(
        byok_failure_cooldown(&anyhow::anyhow!("429 quota exhausted")),
        std::time::Duration::from_secs(300)
    );
    let error = jcode_provider_core::retry_after::error_with_retry_after(
        "429 rate limited".to_string(),
        jcode_provider_core::retry_after::retry_after_body(r#"{"retry_after_seconds":7}"#),
    );
    let delay = byok_failure_cooldown(&error);
    assert!(delay <= std::time::Duration::from_secs(7));
    assert!(delay > std::time::Duration::from_secs(6));
}

#[test]
fn unsupported_provider_never_uses_anthropic_transport() {
    assert!(require_supported_byok_provider("anthropic").is_ok());
    assert!(require_supported_byok_provider("openai").is_ok());
    for provider in ["gemini", "openrouter", "anthropic#2", ""] {
        assert!(require_supported_byok_provider(provider).is_err());
    }
}

async fn byok_mock(
    steps: Vec<(&'static str, u16, String)>,
) -> (ByokTenantProvider, tokio::task::JoinHandle<()>) {
    native_mock("anthropic", steps, None).await
}

// One listener serves both protocols. Every expected request is checked in
// order, and an unexpected request receives no response, failing the bounded
// client timeout rather than accidentally reaching an external service.
async fn native_mock(
    provider: &str,
    steps: Vec<(&'static str, u16, String)>,
    mut after_first_event: Option<tokio::sync::oneshot::Receiver<()>>,
) -> (ByokTenantProvider, tokio::task::JoinHandle<()>) {
    crate::provider::external::register_tenant_native_factory(
        crate::provider::external::ANTHROPIC_RUNTIME,
        |spec| {
            Ok(Arc::new(
                jcode_provider_anthropic_runtime::AnthropicProvider::new_tenant(spec)?,
            ))
        },
    );
    crate::provider::external::register_tenant_native_factory(
        crate::provider::external::OPENAI_RUNTIME,
        |spec| {
            Ok(Arc::new(
                jcode_provider_openai_runtime::TenantOpenAIProvider::new(spec)?,
            ))
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let mut affinities = std::collections::HashMap::new();
        for (expected, status, body) in steps {
            let (expected, affinity) = expected
                .split_once("|affinity|")
                .map_or((expected, None), |(header, id)| (header, Some(id)));
            let (expected, expected_effort) = expected
                .split_once("|effort|")
                .map_or((expected, None), |(header, effort)| (header, Some(effort)));
            let (expected, expected_slot) = expected
                .split_once("|slot|")
                .map_or((expected, None), |(header, slot)| (header, Some(slot)));
            let (expected, rejected_secret) = expected
                .split_once("|rejected|")
                .map_or((expected, None), |(header, secret)| (header, Some(secret)));
            let (expected, expected_model) = expected
                .split_once("|model|")
                .map_or((expected, None), |(header, model)| (header, Some(model)));
            let (mut socket, _) =
                tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept())
                    .await
                    .expect("expected tenant-native request")
                    .unwrap();
            let mut request = Vec::new();
            loop {
                let mut chunk = [0u8; 4096];
                let n = socket.read(&mut chunk).await.unwrap();
                assert_ne!(n, 0, "request ended before its body");
                request.extend_from_slice(&chunk[..n]);
                if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..end]).to_lowercase();
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            line.strip_prefix("content-length: ")
                                .map(|n| n.parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length {
                        assert!(
                            headers.contains(expected),
                            "unexpected request route or credential"
                        );
                        if let Some(id) = affinity {
                            let body: serde_json::Value =
                                serde_json::from_slice(&request[end + 4..end + 4 + length])
                                    .unwrap();
                            let key = body["prompt_cache_key"].as_str().expect("cache affinity");
                            assert!(!key.is_empty() && key.len() <= 64);
                            assert!(key.bytes().all(|b| b.is_ascii_hexdigit()));
                            assert!(headers.lines().any(|l| l == format!("session-id: {key}")));
                            for (scope, prior) in &affinities {
                                assert_eq!(scope == &id, prior == key);
                            }
                            affinities.insert(id, key.to_owned());
                        }
                        if let Some(expected_model) = expected_model {
                            let body: serde_json::Value =
                                serde_json::from_slice(&request[end + 4..end + 4 + length])
                                    .unwrap();
                            assert_eq!(body["model"].as_str(), Some(expected_model));
                        }
                        if let Some(expected_effort) = expected_effort {
                            let body: serde_json::Value =
                                serde_json::from_slice(&request[end + 4..end + 4 + length])
                                    .unwrap();
                            if expected_effort == "persistent-clock-history" {
                                live_routes_tests::assert_persistent_clock_history(&body);
                            } else if expected_effort == "persistent" {
                                assert_eq!(
                                    body["reasoning"],
                                    serde_json::json!({"experimental":{"persistent":{"deadline":"24h"}}})
                                );
                                assert!(
                                    body["tools"]
                                        .as_array()
                                        .unwrap()
                                        .iter()
                                        .any(|tool| tool["type"] == "clock")
                                );
                            } else {
                                assert!(
                                    body["tools"]
                                        .as_array()
                                        .unwrap()
                                        .iter()
                                        .all(|tool| tool["type"] != "clock")
                                );
                                assert!(body["reasoning"].get("experimental").is_none());
                                assert_eq!(
                                    body["reasoning"]["effort"].as_str(),
                                    Some(expected_effort)
                                );
                            }
                        }
                        if let Some(rejected_secret) = rejected_secret {
                            let body: serde_json::Value =
                                serde_json::from_slice(&request[end + 4..end + 4 + length])
                                    .unwrap();
                            assert_eq!(body["rejected_secret"], rejected_secret);
                        }
                        if let Some(expected_slot) = expected_slot {
                            assert!(
                                headers.contains(&format!("x-jcode-provider: {expected_slot}\r\n"))
                            );
                        }
                        if headers.starts_with("get ")
                            || headers.starts_with("post /v1/vault/credential/refresh ")
                        {
                            assert!(headers.contains(TEST_GRANT));
                        } else {
                            assert!(
                                headers.starts_with("post /v1/messages ")
                                    || headers.starts_with("post /v1/responses ")
                            );
                            assert!(!headers.contains(TEST_GRANT));
                        }
                        break;
                    }
                }
            }
            let is_native_success = (200..300).contains(&status)
                && !expected.starts_with("get ")
                && !expected.starts_with("post /v1/vault/")
                && !expected.starts_with("x-jcode-provider:");
            let body = if is_native_success
                && !body.starts_with("event:")
                && !body.starts_with("data:")
            {
                let response: serde_json::Value = serde_json::from_str(&body).unwrap();
                let mut sse = String::new();
                for item in response["content"].as_array().into_iter().flatten() {
                    if let Some(text) = item["text"].as_str() {
                        sse.push_str(&format!(
                            "event: content_block_delta\ndata: {}\n\n",
                            serde_json::json!({"index":0,"delta":{"type":"text_delta","text":text}})
                        ));
                    }
                }
                sse.push_str(&format!("event: message_delta\ndata: {}\n\nevent: message_stop\ndata: {{}}\n\n", serde_json::json!({"delta":{"stop_reason":response["stop_reason"].as_str().unwrap_or("end_turn")}})));
                sse
            } else {
                body
            };
            let content_type = if is_native_success {
                "text/event-stream"
            } else {
                "application/json"
            };
            let headers = format!(
                "HTTP/1.1 {status} Mock\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            if is_native_success && let Some(gate) = after_first_event.take() {
                let (first, rest) = body.split_once("\n\n").unwrap();
                socket
                    .write_all(format!("{headers}{first}\n\n").as_bytes())
                    .await
                    .unwrap();
                gate.await.unwrap();
                socket.write_all(rest.as_bytes()).await.unwrap();
            } else {
                socket
                    .write_all(format!("{headers}{body}").as_bytes())
                    .await
                    .unwrap();
            }
        }
    });
    let path = if provider == "openai" {
        "responses"
    } else {
        "messages"
    };
    (
        ByokTenantProvider {
            proxy_endpoint: endpoint.clone(),
            grant: jcode_serverless::SecretString::new(TEST_GRANT).into(),
            provider_name: provider.to_string(),
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(3))
                .build()
                .unwrap(),
            native_endpoint: Some(format!("{endpoint}/v1/{path}")),
            fallbacks: Default::default(),
            routing_state: Arc::new(routing::Health::Memory(Default::default())),
            turn_quota: Default::default(),
            vault_sync: Default::default(),
            vault_routes: Default::default(),
            exact_route: std::sync::Mutex::new(None),
            cache_key: Default::default(),
            served_account: Arc::default(),
            reasoning_effort: std::sync::RwLock::new(None),
            allow_account_failover: std::sync::atomic::AtomicBool::new(false),
            retry_recoverable_rate_limits: std::sync::atomic::AtomicBool::new(false),
        },
        task,
    )
}

pub(super) fn credential(secret: &str) -> String {
    serde_json::json!({"secret": secret, "routing_revision": 1}).to_string()
}

#[tokio::test]
async fn byok_vault_snapshot_preserves_oauth_type_and_account_id() {
    let (provider, server) = byok_mock(vec![(
        "x-jcode-provider: openai#2\r\n",
        200,
        serde_json::json!({
            "secret": "tenant-oauth-snapshot", "routing_revision": 1,
            "expires_at_unix_ms": 9999999999999_i64, "account_id": "tenant-oauth-account",
        })
        .to_string(),
    )])
    .await;
    let snapshot = provider
        .fetch_secret_slot("openai#2", Some(1))
        .await
        .unwrap();
    assert!(snapshot.oauth);
    assert_eq!(snapshot.account_id.as_deref(), Some("tenant-oauth-account"));
    assert_eq!(snapshot.secret, "tenant-oauth-snapshot");
    server.await.unwrap();
}

pub(super) async fn openai_mock(
    steps: Vec<(&'static str, u16, String)>,
) -> (ByokTenantProvider, tokio::task::JoinHandle<()>) {
    native_mock("openai", steps, None).await
}

pub(super) fn openai_routing_response() -> String {
    let mut response: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
    for (index, route) in response["routing"]["routes"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        route["provider"] = "openai".into();
        route["slot"] = if index == 0 { "openai" } else { "openai#2" }.into();
        route["account_key"] = if index == 0 { "openai:a" } else { "openai:b" }.into();
    }
    response.to_string()
}

pub(super) fn responses_sse(text: &str) -> String {
    format!(
        "data: {}\n\ndata: {}\n\n",
        serde_json::json!({"type":"response.output_text.delta","delta":text}),
        serde_json::json!({"type":"response.completed","response":{"id":"response-test","usage":{"input_tokens":3,"output_tokens":2}}}),
    )
}

#[tokio::test]
async fn opus_56_oauth_continuation_preserves_each_signed_block_at_its_prefix() -> Result<()> {
    use crate::message::{ContentBlock, Role};
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let response = concat!(
        "event: content_block_start\ndata: {\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"summary\"}}\n\n",
        "event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig\"}}\n\n",
        "event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"1\"}}\n\n",
        "event: content_block_stop\ndata: {\"index\":0}\n\n",
        "event: content_block_delta\ndata: {\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"préfix\"}}\n\n",
        "event: content_block_start\ndata: {\"index\":2,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"index\":2,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig2\"}}\n\n",
        "event: content_block_stop\ndata: {\"index\":2}\n\n",
        "event: content_block_delta\ndata: {\"index\":3,\"delta\":{\"type\":\"text_delta\",\"text\":\"answer\"}}\n\n",
        "event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
        "event: message_stop\ndata: {}\n\n"
    );
    for streaming in [true, false] {
        let (provider, server) = byok_mock(vec![
            ("get /v1/vault/routing ", 200, routing_response()),
            (
                "x-jcode-provider: anthropic\r\n",
                200,
                credential("sk-ant-oat-test"),
            ),
            (
                "authorization: bearer sk-ant-oat-test|model|claude-opus-5-6",
                200,
                response.into(),
            ),
        ])
        .await;
        provider.set_model("claude-oauth@a:claude-opus-5-6")?;
        let mut agent = Agent::new(Arc::new(provider), crate::tool::Registry::empty());
        if streaming {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            agent
                .run_once_streaming_mpsc("first", vec![], None, tx)
                .await?;
        } else {
            assert_eq!(agent.run_once_capture("first").await?, "préfixanswer");
        }
        server.await?;
        assert_eq!(agent.last_assistant_text().as_deref(), Some("préfixanswer"));
        let history = agent.gateway_continuation_history().await;
        let reply = history
            .iter()
            .rev()
            .find(|m| m.role == Role::Assistant)
            .unwrap();
        let signed = |text: &str, sig: &str| ContentBlock::AnthropicThinking {
            thinking: text.into(),
            signature: sig.into(),
        };
        let text = |s: &str| ContentBlock::Text {
            text: s.into(),
            cache_control: None,
        };
        assert_eq!(
            reply.content.as_slice(),
            [
                signed("summary", "sig1"),
                text("préfix"),
                signed("", "sig2"),
                text("answer")
            ]
        );
    }
    Ok(())
}

#[tokio::test]
async fn hosted_search_streams_one_input_before_exec_and_replays_the_final_items() -> Result<()> {
    use crate::message::ContentBlock;
    use serde_json::{Value, json};

    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let search = json!({"type":"web_search_call","id":"ws_search","status":"completed",
        "action":{"type":"search","queries":["rust", "cargo"],"intent":"Check releases",
            "sources":[{"title":"Releases", "url":"https://example.org/releases"}]}});
    let failed = json!({"type":"web_search_call","id":"ws_failed","status":"failed"});
    let mut body = String::new();
    for frame in [
        json!({"type":"response.output_item.added","item":{"type":"web_search_call","id":"ws_search","status":"in_progress"}}),
        json!({"type":"response.output_item.added","item":{"type":"web_search_call","id":"ws_failed","status":"searching"}}),
        json!({"type":"response.output_item.added","item":{"type":"web_search_call","id":"ws_search","status":"searching"}}),
        json!({"type":"response.output_item.done","item":failed}),
        json!({"type":"response.output_item.done","item":search}),
    ] {
        body.push_str(&format!("data: {frame}\n\n"));
    }
    body.push_str(&responses_sse("Found it."));
    let (release, gate) = tokio::sync::oneshot::channel();
    let (provider, server) = native_mock(
        "openai",
        vec![
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (PRIMARY_SECRET, 200, body),
        ],
        Some(gate),
    )
    .await;
    provider.set_model("openai-oauth@a:gpt-6.1-sol")?;
    let mut agent = crate::agent::Agent::new(Arc::new(provider), crate::tool::Registry::empty());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let turn = agent.run_once_streaming_mpsc("Look it up", vec![], None, tx);
    let collect = async move {
        let mut events = Vec::new();
        let mut release = Some(release);
        while let Some(event) = rx.recv().await {
            let event = serde_json::to_value(event).unwrap();
            if event["type"] == "tool_start" && event["id"] == "ws_search" {
                // The provider cannot finish until the client sees this start.
                release.take().unwrap().send(()).unwrap();
            }
            if event["type"].as_str().unwrap().starts_with("tool_") {
                events.push(event);
            }
        }
        events
    };
    let (result, events) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(turn, collect)
    })
    .await?;
    result?;
    server.await?;
    let timeline: Vec<_> = events
        .iter()
        .map(|e| (e["type"].as_str().unwrap(), e["id"].as_str().unwrap()))
        .collect();
    assert_eq!(
        timeline,
        [
            ("tool_start", "ws_search"),
            ("tool_start", "ws_failed"),
            ("tool_exec", "ws_failed"),
            ("tool_done", "ws_failed"),
            ("tool_input", "ws_search"),
            ("tool_exec", "ws_search"),
            ("tool_done", "ws_search"),
        ]
    );
    assert_eq!(events[0]["name"], "web_search");
    assert_eq!(events[3]["output"], "Web search failed");
    assert!(events[3]["error"].is_string());
    assert!(events[6].get("error").is_none());
    assert!(
        events[6]["output"]
            .as_str()
            .unwrap()
            .contains("https://example.org/releases")
    );
    let input: Value = serde_json::from_str(events[4]["delta"].as_str().unwrap())?;
    assert_eq!(
        input,
        json!({"query":"rust, cargo", "queries":["rust", "cargo"], "intent":"Check releases"})
    );
    let session = agent.session_for_history();
    let items: Vec<_> = session
        .messages
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|block| match block {
            ContentBlock::ProviderNative { item, .. } => Some(item),
            _ => None,
        })
        .collect();
    assert_eq!(items, [&failed, &search]);
    let saved = agent
        .get_history()
        .into_iter()
        .filter_map(|m| m.tool_data)
        .find(|t| t.id == "ws_search")
        .unwrap();
    assert_eq!(saved.input, input);
    assert_eq!(saved.intent.as_deref(), Some("Check releases"));
    Ok(())
}

#[test]
fn byok_manifest_auth_identity_is_authoritative() {
    assert!(account_oauth_mode("openai", "openai:legacy-account").unwrap());
    assert!(account_oauth_mode("anthropic", "claude:legacy-account").unwrap());
    assert!(!account_oauth_mode("openai", "openai-api").unwrap());
    assert!(!account_oauth_mode("anthropic", "anthropic-api").unwrap());
    assert!(account_oauth_mode("openai", "claude:wrong-provider").is_err());
    assert!(!initial_auth_rejection(&anyhow::anyhow!(
        "provider failed model1401"
    )));
}

#[tokio::test]
async fn byok_openai_legacy_jwt_infers_account_and_opaque_snapshot_fails_closed() {
    use base64::Engine;
    let claims = serde_json::json!({"https://api.openai.com/auth":{"chatgpt_account_id":"tenant-jwt-account"}});
    let jwt = format!(
        "header.{}.signature",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let (provider, server) = openai_mock(vec![
        ("x-jcode-provider: openai\r\n", 200, credential(&jwt)),
        (
            "x-jcode-provider: openai\r\n",
            200,
            credential("opaque-ambiguous-token"),
        ),
    ])
    .await;
    let snapshot = provider.fetch_secret_slot("openai", Some(1)).await.unwrap();
    assert!(snapshot.oauth);
    assert_eq!(snapshot.account_id.as_deref(), Some("tenant-jwt-account"));
    let error = provider
        .fetch_secret_slot("openai", Some(1))
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("routing metadata"));
    assert!(!error.to_string().contains("opaque-ambiguous-token"));
    server.await.unwrap();
}

#[tokio::test]
async fn hosted_cache_affinity_is_stable_across_rounds_but_private_to_the_session() -> Result<()> {
    use futures::TryStreamExt;
    let mut steps = Vec::new();
    for expected in [
        "post /v1/responses |affinity|parent",
        "post /v1/responses |affinity|parent",
        "post /v1/responses |affinity|child",
        "post /v1/responses |affinity|parent",
        "post /v1/responses |affinity|other-tenant",
    ] {
        steps.extend([
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (expected, 200, responses_sse("ok")),
        ]);
    }
    let (provider, server) = openai_mock(steps).await;
    provider.set_model("openai-oauth@a:gpt-6.3-astra")?;
    let scope = |tenant, session| TenantId::remote(tenant).unwrap().session_key(session);
    provider.set_session_id(&scope("tenant-a", "chat"));
    let child = provider.fork();
    async fn run(p: &dyn Provider) -> Result<()> {
        p.complete(&[], &[], "", None)
            .await?
            .try_collect::<Vec<_>>()
            .await?;
        Ok(())
    }
    run(&provider).await?;
    run(child.as_ref()).await?;
    child.set_session_id(&scope("tenant-a", "other"));
    run(child.as_ref()).await?;
    run(&provider).await?;
    provider.set_session_id(&scope("tenant-b", "chat"));
    run(&provider).await?;
    server.await?;
    Ok(())
}

#[tokio::test]
async fn byok_astra_oauth_persistent_uses_codex_effort() {
    use futures::StreamExt;
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, openai_routing_response()),
        (
            "x-jcode-provider: openai\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (
            "sk-primary-regression-secret|model|gpt-6.3-astra|effort|disabled",
            200,
            responses_sse("ok"),
        ),
    ])
    .await;
    provider.set_model("openai-oauth@a:gpt-6.1-sol").unwrap();
    assert!(provider.set_reasoning_effort("persistent").is_err());
    provider.set_model("openai-oauth@a:gpt-6.3-astra").unwrap();
    // The tenant transport must select Persistent without a client override.
    let stream = provider.complete(&[], &[], "", None).await.unwrap();
    let events: Vec<_> = stream.collect().await;
    server.await.unwrap();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "ok"))
    );
}

#[tokio::test]
async fn byok_astra_api_persistent_retries_at_max_on_clock_rejection() {
    use futures::StreamExt;
    let mut routing: serde_json::Value = serde_json::from_str(&openai_routing_response()).unwrap();
    routing["routing"]["routes"][0]["account_key"] = "openai-api".into();
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, routing.to_string()),
        (
            "x-jcode-provider: openai\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (
            "sk-primary-regression-secret|model|gpt-6.3-astra|effort|persistent",
            400,
            r#"{"detail":"Unsupported tool type: clock"}"#.into(),
        ),
        (
            "sk-primary-regression-secret|model|gpt-6.3-astra|effort|max",
            200,
            responses_sse("ok"),
        ),
    ])
    .await;
    provider.set_model("openai-api-key:gpt-6.3-astra").unwrap();
    let events: Vec<_> = provider
        .complete(&[], &[], "", None)
        .await
        .unwrap()
        .collect()
        .await;
    server.await.unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Ok(StreamEvent::TextDelta(text)) if text == "ok"))
    );
}

#[tokio::test]
async fn byok_turn_remembers_only_a_working_persistent_repair_on_the_same_route() -> Result<()> {
    use futures::TryStreamExt;
    let routing = ("get /v1/vault/routing ", 200, openai_routing_response());
    let login = (
        "x-jcode-provider: openai\r\n",
        200,
        credential(PRIMARY_SECRET),
    );
    let original = "sk-primary-regression-secret|model|gpt-6.3-astra|effort|disabled";
    let repaired = "sk-primary-regression-secret|model|gpt-6.3-astra|effort|max";
    let rejection = r#"{"detail":"Use a configuration_update to switch to persistent reasoning after the first request."}"#;
    let (provider, server) = openai_mock(vec![
        routing.clone(),
        login.clone(),
        (original, 400, rejection.into()),
        (repaired, 200, responses_sse("one")),
        // Tool rounds still resolve credentials, but need no doomed POST.
        routing.clone(),
        login.clone(),
        (repaired, 200, responses_sse("two")),
        // A new worker fork does not inherit its parent's permission.
        routing.clone(),
        login,
        (original, 200, responses_sse("fork")),
        // Even the same slot and revision can contain a renewed secret.
        routing,
        (
            "x-jcode-provider: openai\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (
            "sk-alternate-regression-secret|model|gpt-6.3-astra|effort|disabled",
            200,
            responses_sse("fresh"),
        ),
    ])
    .await;
    provider.set_model("openai-oauth@a:gpt-6.3-astra")?;
    provider.set_reasoning_effort("persistent")?;
    let fork = provider.fork();
    for (route, text) in [
        (&provider as &dyn Provider, "one"),
        (&provider, "two"),
        (fork.as_ref(), "fork"),
        (&provider, "fresh"),
    ] {
        let events = route
            .complete(&[Message::user("question")], &[], "", None)
            .await?
            .try_collect::<Vec<_>>()
            .await?;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, StreamEvent::TextDelta(t) if t == text))
        );
        assert_eq!(route.reasoning_effort().as_deref(), Some("persistent"));
    }
    server.await?;
    Ok(())
}

#[tokio::test]
async fn byok_turn_remembers_an_accepted_plan_fallback_but_not_after_pinning() -> Result<()> {
    use futures::TryStreamExt;
    let routing = ("get /v1/vault/routing ", 200, openai_routing_response());
    let login = (
        "x-jcode-provider: openai\r\n",
        200,
        credential(PRIMARY_SECRET),
    );
    let original = OPENAI_DEFAULT_REQUEST;
    let repaired = "sk-primary-regression-secret|model|gpt-6-luna";
    let denial = r#"{"error":{"code":"model_not_in_account"}}"#;
    let (provider, server) = openai_mock(vec![
        routing.clone(),
        login.clone(),
        (original, 400, denial.into()),
        (repaired, 200, responses_sse("one")),
        routing.clone(),
        login.clone(),
        (repaired, 200, responses_sse("two")),
        routing,
        login,
        (original, 400, denial.into()),
    ])
    .await;
    provider.set_model(&format!(
        "openai-oauth@a:{}",
        jcode_provider_core::DEFAULT_OPENAI_MODEL
    ))?;
    provider.set_automatic_model_fallback(Some(true));
    for _ in 0..2 {
        provider
            .complete(&[], &[], "", None)
            .await?
            .try_collect::<Vec<_>>()
            .await?;
    }
    provider.set_automatic_model_fallback(Some(false));
    let err = provider
        .complete(&[], &[], "", None)
        .await
        .err()
        .expect("pinned model was substituted");
    assert!(
        err.is::<jcode_provider_core::models::ChatGptModelUnavailable>(),
        "{err:#}"
    );
    server.await?;
    Ok(())
}

#[tokio::test]
async fn live_turn_recovers_weekly_oauth_before_any_metered_credential_lookup() -> Result<()> {
    use jcode_provider_core::{QuotaObservation, VaultRoutingManifest};
    use jcode_serverless::gateway::TurnContext;
    let now = routing::now_unix_ms();
    let root = tempfile::tempdir()?;
    let store =
        jcode_serverless::TenantStore::for_tenant(root.path(), TenantId::remote("turn-quota")?)?;
    let mut manifest: VaultRoutingManifest = serde_json::from_value(serde_json::json!({
        "version":1, "failover_enabled":true, "routes":[
            {"provider":"openai", "slot":"openai", "account_key":"openai-api", "priority":2, "auto_switch":true},
            {"provider":"openai", "slot":"openai#2", "account_key":"openai:personal", "priority":1, "auto_switch":true},
            {"provider":"openai", "slot":"openai#3", "account_key":"openai:work", "priority":0, "auto_switch":true}
        ]
    }))?;
    let denial = QuotaObservation::Exhausted {
        observed_unix_ms: now - 120_000,
        reset_unix_ms: now + 3_600_000,
    };
    manifest.routes[1].set_quota_observation(denial);
    let snapshot = serde_json::json!({"routing_revision":1, "routing":manifest}).to_string();
    let (mut provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, snapshot.clone()),
        (
            "x-jcode-provider: openai#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (ALTERNATE_SECRET, 200, responses_sse("personal")),
        // A later turn has no new probe. The proxy still has the old wall.
        ("get /v1/vault/routing ", 200, snapshot),
        (
            "x-jcode-provider: openai#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (ALTERNATE_SECRET, 200, responses_sse("personal-pinned")),
    ])
    .await;
    provider.routing_state = Arc::new(routing::Health::Shared(store.clone()));
    provider
        .routing_state
        .update(|state| {
            state.mark_success(&manifest.routes[0], now - 120_000);
            state.mark_exhausted(&manifest.routes[1], now + 86_400_000, now - 90_000);
        })
        .await?;
    let turn: TurnContext = serde_json::from_value(serde_json::json!({
        "allow_account_failover":true, "account_quota":{
            "openai:personal":QuotaObservation::Headroom { observed_unix_ms: now-1_000, valid_until_unix_ms: now+60_000 },
            "openai:work":denial,
            "openai:unregistered":QuotaObservation::Headroom { observed_unix_ms: now-2_000, valid_until_unix_ms: now+60_000 }
        }
    }))?;
    provider.set_model("openai-oauth@personal:gpt-future-native-2077")?;
    provider.set_automatic_account_failover(turn.allow_account_failover);
    provider.set_turn_quota(&turn.account_quota);
    drop(provider.fork().complete(&[], &[], "", None).await?);
    assert_eq!(
        provider.serving_account_key().as_deref(),
        Some("openai:personal")
    );
    provider.turn_quota = Default::default();
    provider.set_automatic_account_failover(false);
    provider.routing_state = Arc::new(routing::Health::Shared(store.clone()));
    drop(provider.complete(&[], &[], "", None).await?);
    server.await?;
    let restarted = routing::Health::Shared(store).read().await?;
    assert!(manifest.routes[1].quota_exhausted_at(now + 600_000));
    assert!(restarted.ready(&manifest.routes[1], now + 600_000));
    Ok(())
}

#[tokio::test]
async fn model_only_403_rotates_only_with_consent_and_leaves_sibling_models_ready() -> Result<()> {
    for automatic in [false, true] {
        let mut steps = vec![
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (
                PRIMARY_SECRET,
                403,
                r#"{"error":{"message":"Your account does not have access to this model"}}"#.into(),
            ),
        ];
        if automatic {
            steps.extend([
                (
                    "x-jcode-provider: openai#2\r\n",
                    200,
                    credential(ALTERNATE_SECRET),
                ),
                (ALTERNATE_SECRET, 200, responses_sse("alternate")),
            ]);
        }
        steps.extend([
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (
                "sk-primary-regression-secret|model|gpt-future-sibling-2077",
                200,
                responses_sse("sibling"),
            ),
        ]);
        let (provider, server) = openai_mock(steps).await;
        provider.set_model("openai-oauth@a:gpt-future-native-2077")?;
        provider.set_automatic_account_failover(automatic);
        let first = provider.complete(&[], &[], "", None).await;
        if automatic {
            drop(first?);
            assert_eq!(provider.serving_account_key().as_deref(), Some("openai:b"));
        } else {
            let err = first.err().expect("a pinned model may not rotate");
            assert!(err.to_string().contains("403"), "{err}");
        }
        provider.set_model("openai-oauth@a:gpt-future-sibling-2077")?;
        provider.set_automatic_account_failover(false);
        drop(provider.complete(&[], &[], "", None).await?);
        server.await?;
        assert_eq!(provider.serving_account_key().as_deref(), Some("openai:a"));
    }
    Ok(())
}

#[tokio::test]
async fn byok_automatic_source_rotates_but_manual_pin_does_not() {
    use futures::StreamExt;
    for automatic in [false, true] {
        let mut steps = vec![
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (
                "sk-primary-regression-secret|model|gpt-future-native-2077|effort|high",
                429,
                "rate limit exceeded".into(),
            ),
        ];
        if automatic {
            steps.extend([
                (
                    "x-jcode-provider: openai#2\r\n",
                    200,
                    credential(ALTERNATE_SECRET),
                ),
                (
                    "sk-alternate-regression-secret|model|gpt-future-native-2077|effort|high",
                    200,
                    responses_sse("rotated"),
                ),
            ]);
        }
        let (provider, server) = openai_mock(steps).await;
        provider
            .set_model("openai-oauth@a:gpt-future-native-2077")
            .unwrap();
        provider.set_automatic_account_failover(automatic);
        provider.set_reasoning_effort("high").unwrap();
        let result = provider.complete(&[], &[], "", None).await;
        if automatic {
            let events: Vec<_> = result.unwrap().collect().await;
            assert!(events.iter().any(
                |event| matches!(event, Ok(StreamEvent::TextDelta(text)) if text == "rotated")
            ));
        } else {
            assert!(result.is_err());
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn byok_fork_retries_short_burst_before_touching_an_alternate() {
    use futures::StreamExt;
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, openai_routing_response()),
        (
            "x-jcode-provider: openai\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (
            PRIMARY_SECRET,
            429,
            r#"{"error":{"message":"Too many requests"},"retry_after_seconds":1}"#.into(),
        ),
        (PRIMARY_SECRET, 200, responses_sse("recovered")),
    ])
    .await;
    provider.set_retry_recoverable_rate_limits(true);
    let fork = provider.fork();
    provider.set_retry_recoverable_rate_limits(false);
    let events = fork
        .complete(&[], &[], "", None)
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    server.await.unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Ok(StreamEvent::TextDelta(t)) if t == "recovered"))
    );
    assert_eq!(fork.serving_account_key().as_deref(), Some("openai:a"));
}

#[tokio::test]
async fn byok_primary_without_rotation_obeys_its_previous_cooldown() {
    let mut manifest: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
    manifest["routing"]["failover_enabled"] = false.into();
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, manifest.to_string()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (PRIMARY_SECRET, 429, "rate limited".into()),
        ("get /v1/vault/routing ", 200, manifest.to_string()),
    ])
    .await;
    let first = provider.complete(&[], &[], "", None).await.err().unwrap();
    assert!(first.to_string().contains("429"));
    let second = provider
        .fork()
        .complete(&[], &[], "", None)
        .await
        .err()
        .unwrap();
    server.await.unwrap();
    assert!(second.to_string().contains("cooling down"));
}

#[path = "serverless_native_retry_tests.rs"]
mod native_retry;

#[tokio::test]
async fn pinned_account_preserves_a_verified_plan_reset_across_gateway_generations() -> Result<()> {
    // Same HTTP status and human text, but only the first response actually
    // confirms an account-wide plan reset. Never infer it from a 429 alone.
    for (kind, expected) in [
        ("usage_limit_reached", VaultRouteError::Exhausted),
        ("rate_limit_error", VaultRouteError::CoolingDown),
    ] {
        let root = tempfile::tempdir()?;
        let store =
            || jcode_serverless::TenantStore::for_tenant(root.path(), TenantId::remote("plan")?);
        let error = serde_json::json!({"error": {
            "type": kind, "message": "The usage limit has been reached", "resets_in_seconds": 3600
        }});
        let (mut provider, server) = openai_mock(vec![
            ("get /v1/vault/routing ", 200, openai_routing_response()),
            (
                "x-jcode-provider: openai\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (PRIMARY_SECRET, 429, error.to_string()),
            // A new turn may refresh metadata, but must not fetch a second
            // secret, rerun inference, or silently spend a different account.
            ("get /v1/vault/routing ", 200, openai_routing_response()),
        ])
        .await;
        provider.routing_state = Arc::new(routing::Health::Shared(store()?));
        provider.set_model("openai-oauth@a:gpt-future-native-2077")?;
        let first = provider.complete(&[], &[], "", None).await.err().unwrap();
        assert_eq!(
            jcode_provider_core::retry_after::quota_reset_unix_ms_from_error(&first).is_some(),
            kind == "usage_limit_reached",
            "{first}"
        );
        provider.routing_state = Arc::new(routing::Health::Shared(store()?));
        let next = provider.complete(&[], &[], "", None).await.err().unwrap();
        server.await?;
        assert_eq!(next.downcast_ref(), Some(&expected), "{next}");
        assert!(provider.serving_account_key().is_none());
    }
    Ok(())
}

#[tokio::test]
async fn other_generation_cooldown_prevents_pinned_and_pooled_lookup() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store =
        || jcode_serverless::TenantStore::for_tenant(root.path(), TenantId::remote("overlap")?);
    let health = routing::Health::Shared(store()?);
    let snapshot: RoutingSnapshot = serde_json::from_str(&routing_response())?;
    let manifest = snapshot.routing.unwrap();
    let (mut provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (
            ALTERNATE_SECRET,
            200,
            r#"{"content":[],"stop_reason":"end_turn"}"#.into(),
        ),
    ])
    .await;
    provider.routing_state = Arc::new(routing::Health::Shared(store()?));
    provider.set_model("claude-oauth@a:claude-sonnet-4-6")?;
    let now = routing::now_unix_ms();
    assert!(
        provider
            .routing_state
            .read()
            .await?
            .ready(&manifest.routes[0], now)
    );
    health
        .update(|s| s.mark_unavailable(&manifest.routes[0], now + 300_000, now))
        .await?;
    let err = provider.complete(&[], &[], "", None).await.err().unwrap();
    assert_eq!(err.downcast_ref(), Some(&VaultRouteError::CoolingDown));
    provider.set_automatic_account_failover(true);
    drop(provider.fork().complete(&[], &[], "", None).await?);
    server.await?;
    assert_eq!(provider.serving_account_key().as_deref(), Some("claude:b"));
    let latest = health.read().await?;
    assert!(!latest.ready(&manifest.routes[0], now + 299_999));
    assert!(latest.ready(&manifest.routes[1], now));
    Ok(())
}

#[test]
fn byok_rotation_only_handles_account_specific_failures() {
    for message in [
        "429 rate limited",
        "401 unauthorized",
        "usage_limit_reached",
    ] {
        assert!(byok_error_should_rotate(&anyhow::anyhow!(message)));
    }
    for message in [
        "OpenAI API error 400 Bad Request: invalid parameter rate_limit",
        "Anthropic API error (404 Not Found): 401 unauthorized",
        "OpenAI API error 503 Service Unavailable: quota",
        "413 context length exceeded",
        "429 context window exceeded",
        "connection reset",
        "timeout",
        "invalid request",
    ] {
        assert!(!byok_error_should_rotate(&anyhow::anyhow!(message)));
    }
    let transport = reqwest::Client::new().get("http://[").build().unwrap_err();
    assert!(!byok_error_should_rotate(&anyhow::Error::new(transport)));
}

fn routing_response() -> String {
    serde_json::json!({
        "routing_revision": 1,
        "routing": {
            "version": 1,
            "failover_enabled": true,
            "routes": [
                {"slot": "anthropic", "account_key": "claude:a", "provider": "anthropic", "priority": 1, "auto_switch": true},
                {"slot": "anthropic#2", "account_key": "claude:b", "provider": "anthropic", "priority": 1, "auto_switch": true}
            ]
        }
    }).to_string()
}

#[tokio::test]
async fn byok_exact_route_unpinned_restore_uses_api_only_primary() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for (name, header, response) in [
        (
            "anthropic",
            "x-jcode-provider: anthropic\r\n",
            r#"{"content":[],"stop_reason":"end_turn"}"#.to_owned(),
        ),
        (
            "openai",
            "x-jcode-provider: openai\r\n",
            responses_sse("ok"),
        ),
    ] {
        let key = format!("{name}-api");
        let snapshot = serde_json::json!({
            "routing_revision": 1,
            "routing": {"version": 1, "failover_enabled": false, "routes": [{
                "provider": name, "slot": name, "account_key": key,
                "priority": 1, "auto_switch": false
            }]}
        });
        let (provider, server) = native_mock(
            name,
            vec![
                ("get /v1/vault/routing ", 200, snapshot.to_string()),
                (header, 200, credential(PRIMARY_SECRET)),
                (PRIMARY_SECRET, 200, response),
            ],
            None,
        )
        .await;
        // Mirror the gateway's session for a turn with no client route. Attaching
        // the agent re-applies this model with a provider-only prefix.
        let provider = Arc::new(provider);
        let model = provider.model();
        let mut session = Session::create(None, None);
        session.use_external_store();
        session.model = Some(model.clone());
        session.provider_key = Some(name.into());
        session.route_api_method = None;
        let registry = serverless_registry(provider.clone()).await;
        let _agent = Agent::new_with_session(provider.clone(), registry, session, None);
        assert_eq!(provider.model(), model);
        let _stream = provider.complete(&[], &[], "", None).await?;
        assert_eq!(provider.serving_account_key(), Some(key));
        server.await?;
    }
    Ok(())
}

#[tokio::test]
async fn byok_exact_route_restore_preserves_model_and_saved_pins() -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let (provider, server) = byok_mock(vec![]).await;
    let model = "claude-future-2099";
    for (method, oauth, label) in [
        (None, None, None),
        (Some("anthropic-api-key"), Some(false), None),
        (Some("claude-oauth"), Some(true), None),
        (Some("claude-oauth@Personal"), Some(true), Some("Personal")),
    ] {
        let restored = crate::provider::restore_session_model(
            &provider,
            model,
            Some("anthropic"),
            method,
            false,
        )?;
        assert!(restored.healed_route.is_none());
        assert!(provider.set_model("openai:other").is_err());
        let route = provider.exact_route.lock().unwrap();
        let route = route.as_ref().unwrap();
        assert_eq!(route.model, model);
        assert_eq!(route.oauth, oauth);
        assert_eq!(route.label.as_deref(), label);
    }
    server.await?;
    Ok(())
}

#[tokio::test]
async fn byok_exact_route_resolves_fresh_manual_slot_without_failover() {
    let mut snapshot: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
    snapshot["routing"]["failover_enabled"] = false.into();
    snapshot["routing"]["routes"][1]["auto_switch"] = false.into();
    snapshot["routing"]["routes"][1]["slot"] = "anthropic#7".into();
    let secret = "sk-ant-oat-exact-account";
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, snapshot.to_string()),
        ("x-jcode-provider: anthropic#7\r\n", 200, credential(secret)),
        (
            "sk-ant-oat-exact-account|model|claude-future-exact-2077",
            429,
            "rate limited".into(),
        ),
        ("get /v1/vault/routing ", 200, snapshot.to_string()),
    ])
    .await;
    provider
        .set_model("claude-oauth@b:claude-future-exact-2077")
        .unwrap();
    assert_eq!(provider.model(), "claude-future-exact-2077");
    assert_eq!(provider.oauth_account_label().as_deref(), Some("b"));
    let error = provider.complete(&[], &[], "", None).await.err().unwrap();
    assert!(error.to_string().contains("429"));
    let fork = provider.fork();
    let error = fork.complete(&[], &[], "", None).await.err().unwrap();
    assert!(
        error
            .to_string()
            .contains("selected serverless account is cooling down")
    );
    server.await.unwrap();
}

#[tokio::test]
async fn byok_exact_route_missing_account_and_legacy_proxy_never_fetch_primary() {
    for (status, snapshot) in [(200, routing_response()), (404, "{}".into())] {
        let (provider, server) =
            byok_mock(vec![("get /v1/vault/routing ", status, snapshot)]).await;
        provider
            .set_model("claude-oauth@missing:claude-future-2077")
            .unwrap();
        assert!(provider.complete(&[], &[], "", None).await.is_err());
        server.await.unwrap();
    }
}

#[tokio::test]
async fn byok_gateway_compacts_both_native_providers() {
    for (provider, server) in [byok_mock(vec![]).await, openai_mock(vec![]).await] {
        assert!(provider.supports_compaction());
        assert!(provider.uses_jcode_compaction());
        server.await.unwrap();
    }
}

#[tokio::test]
async fn byok_exact_route_forks_own_model_and_account_state() {
    let (provider, server) = byok_mock(vec![]).await;
    provider
        .set_model("claude-oauth@a:claude-original-2077")
        .unwrap();
    let fork = provider.fork();
    fork.set_model("claude-oauth@b:claude-fork-2077").unwrap();
    assert_eq!(provider.model(), "claude-original-2077");
    assert_eq!(provider.oauth_account_label().as_deref(), Some("a"));
    assert_eq!(fork.model(), "claude-fork-2077");
    assert_eq!(fork.oauth_account_label().as_deref(), Some("b"));
    server.await.unwrap();
}

#[tokio::test]
async fn byok_429_rotates_to_alternate_and_returns_events() {
    use futures::StreamExt;
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (PRIMARY_SECRET, 429, "rate limited".to_string()),
        (
            "x-jcode-provider: anthropic#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (
            ALTERNATE_SECRET,
            200,
            serde_json::json!({
                "content": [{"type": "text", "text": "alternate succeeded"}],
                "stop_reason": "end_turn"
            })
            .to_string(),
        ),
    ])
    .await;
    let mut events = provider.complete(&[], &[], "", None).await.unwrap();
    let mut text = String::new();
    let mut ended = false;
    let mut connection = false;
    while let Some(event) = events.next().await {
        match event.unwrap() {
            StreamEvent::TextDelta(delta) => text.push_str(&delta),
            StreamEvent::MessageEnd { stop_reason } => {
                ended = stop_reason.as_deref() == Some("end_turn")
            }
            StreamEvent::ConnectionType { .. } => connection = true,
            _ => {}
        }
    }
    assert_eq!(text, "alternate succeeded");
    assert!(ended);
    assert!(
        connection,
        "native connection metadata must not be discarded"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn byok_nonretryable_error_does_not_rotate_or_leak_secrets() {
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (
            PRIMARY_SECRET,
            400,
            format!("invalid request {PRIMARY_SECRET} {TEST_GRANT}"),
        ),
    ])
    .await;
    let error = match provider.complete(&[], &[], "", None).await {
        Err(error) => format!("{error:#}"),
        Ok(_) => panic!("expected nonretryable upstream error"),
    };
    assert!(error.contains("400"));
    assert!(error.contains("invalid request"));
    assert!(!error.contains(PRIMARY_SECRET));
    assert!(!error.contains(TEST_GRANT));
    server.await.unwrap();
}

#[tokio::test]
async fn byok_missing_alternate_preserves_last_upstream_error_without_secrets() {
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (
            PRIMARY_SECRET,
            429,
            format!("rate limited {PRIMARY_SECRET} {TEST_GRANT}"),
        ),
        (
            "x-jcode-provider: anthropic#2\r\n",
            404,
            format!("missing {ALTERNATE_SECRET} {TEST_GRANT}"),
        ),
    ])
    .await;
    let error = match provider.complete(&[], &[], "", None).await {
        Err(error) => format!("{error:#}"),
        Ok(_) => panic!("expected final upstream error"),
    };
    assert!(error.contains("429"));
    assert!(error.contains("rate limited"));
    for secret in [PRIMARY_SECRET, ALTERNATE_SECRET, TEST_GRANT] {
        assert!(!error.contains(secret));
    }
    server.await.unwrap();
}

#[tokio::test]
async fn byok_missing_primary_does_not_expose_proxy_body() {
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic\r\n",
            404,
            format!("{PRIMARY_SECRET} {TEST_GRANT}"),
        ),
    ])
    .await;
    let error = match provider.complete(&[], &[], "", None).await {
        Err(error) => format!("{error:#}"),
        Ok(_) => panic!("expected missing credential"),
    };
    assert!(error.contains("404"));
    assert!(!error.contains(PRIMARY_SECRET));
    assert!(!error.contains(TEST_GRANT));
    server.await.unwrap();
}

#[tokio::test]
async fn byok_legacy_manual_disabled_and_unknown_versions_never_guess_alternates() {
    for policy in [
        "legacy",
        "manual-source",
        "manual-target",
        "disabled",
        "version",
    ] {
        let mut snapshot: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
        match policy {
            "manual-source" => snapshot["routing"]["routes"][0]["auto_switch"] = false.into(),
            "manual-target" => snapshot["routing"]["routes"][1]["auto_switch"] = false.into(),
            "disabled" => snapshot["routing"]["failover_enabled"] = false.into(),
            "version" => snapshot["routing"]["version"] = 99.into(),
            _ => {}
        }
        let (provider, server) = byok_mock(vec![
            (
                "get /v1/vault/routing ",
                if policy == "legacy" { 404 } else { 200 },
                snapshot.to_string(),
            ),
            (
                "x-jcode-provider: anthropic\r\n",
                200,
                credential(PRIMARY_SECRET),
            ),
            (PRIMARY_SECRET, 429, "rate limited".into()),
        ])
        .await;
        let error = provider.complete(&[], &[], "", None).await.err().unwrap();
        assert!(error.to_string().contains("429"), "{policy}: {error}");
        server.await.unwrap();
    }
}

#[path = "serverless_runtime/live_routes_tests.rs"]
mod live_routes_tests;

#[path = "serverless_runtime/renewal_tests.rs"]
mod renewal_tests;

#[path = "serverless_vault_revision_tests.rs"]
mod vault_revision;

#[tokio::test]
async fn byok_retry_hint_survives_sanitized_upstream_error() {
    let mut snapshot: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
    snapshot["routing"]["routes"][1]["auto_switch"] = false.into();
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, snapshot.to_string()),
        ("x-jcode-provider: anthropic\r\n", 200, credential(PRIMARY_SECRET)),
        (PRIMARY_SECRET, 429, serde_json::json!({"retry_after_seconds": 30, "message": format!("rate limited {PRIMARY_SECRET}")}).to_string()),
    ]).await;
    let error = provider.complete(&[], &[], "", None).await.err().unwrap();
    let delay = jcode_provider_core::retry_after::retry_after_from_error(&error).unwrap();
    assert!(delay > std::time::Duration::from_secs(1));
    assert!(delay <= std::time::Duration::from_secs(30));
    assert!(!error.to_string().contains(PRIMARY_SECRET));
    server.await.unwrap();
}

#[tokio::test]
async fn byok_context_error_never_rotates_even_with_pool_consent() {
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (PRIMARY_SECRET, 413, "context length exceeded".into()),
    ])
    .await;
    assert!(
        provider
            .complete(&[], &[], "", None)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("413")
    );
    server.await.unwrap();
}

#[tokio::test]
async fn byok_success_and_cooldown_survive_forks_and_slot_reordering() {
    let mut reordered: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
    reordered["routing_revision"] = 2.into();
    reordered["routing"]["routes"][0]["slot"] = "anthropic#2".into();
    reordered["routing"]["routes"][1]["slot"] = "anthropic".into();
    let success = serde_json::json!({"content": [], "stop_reason": "end_turn"}).to_string();
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, routing_response()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            credential(PRIMARY_SECRET),
        ),
        (
            PRIMARY_SECRET,
            429,
            r#"{"retry_after_seconds":30,"message":"rate limited"}"#.into(),
        ),
        (
            "x-jcode-provider: anthropic#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (ALTERNATE_SECRET, 200, success.clone()),
        ("get /v1/vault/routing ", 200, reordered.to_string()),
        (
            "x-jcode-provider: anthropic\r\n",
            200,
            serde_json::json!({"secret": ALTERNATE_SECRET, "routing_revision": 2}).to_string(),
        ),
        (ALTERNATE_SECRET, 200, success),
    ])
    .await;
    drop(provider.complete(&[], &[], "", None).await.unwrap());
    drop(provider.fork().complete(&[], &[], "", None).await.unwrap());
    server.await.unwrap();
}

#[tokio::test]
async fn byok_priority_and_known_exhaustion_precede_manifest_order() {
    let mut snapshot: serde_json::Value = serde_json::from_str(&routing_response()).unwrap();
    snapshot["routing"]["routes"][0]["known_exhausted"] = true.into();
    snapshot["routing"]["routes"][1]["priority"] = 0.into();
    let (provider, server) = byok_mock(vec![
        ("get /v1/vault/routing ", 200, snapshot.to_string()),
        (
            "x-jcode-provider: anthropic#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (
            ALTERNATE_SECRET,
            200,
            serde_json::json!({"content": [], "stop_reason":"end_turn"}).to_string(),
        ),
    ])
    .await;
    drop(provider.complete(&[], &[], "", None).await.unwrap());
    server.await.unwrap();
}

#[path = "serverless_reverse_worker_tests.rs"]
mod reverse_worker;
