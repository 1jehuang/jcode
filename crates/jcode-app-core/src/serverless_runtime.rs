//! Wires `jcode_serverless::gateway::ServerlessGateway` to the real `Agent`
//! loop and reverse-connected `remote_exec` workers.
//!
//! A local machine behind NAT connects outbound to
//! `POST /v1/sessions/<id>/worker` (`Upgrade: jcode-exec-worker`), and turns
//! sent to `POST /v1/sessions/<id>/turn` run the full `Agent` + `Registry`
//! loop, routing workspace tools (`bash`, `read`, `write`, `edit`,
//! `apply_patch`, `agentgrep`) back over that reverse connection.

use crate::agent::Agent;
use crate::provider::Provider;
use crate::session::Session;
use crate::tool::{Registry, remote_exec};
use anyhow::Result;
use jcode_serverless::auth_proxy::TenantGrantSigner;
use jcode_serverless::gateway::{
    GatewayHandlers, ServerlessGateway, TurnExecutor, TurnRequest, TurnResult, WorkerAttachHandler,
};
use jcode_serverless::{TenantContext, TenantId};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

#[path = "serverless_runtime/conversation.rs"]
mod conversation;

/// Missing optional configuration is normal, invalid Unicode is a configuration error.
fn optional_env(key: &str) -> Option<String> {
    match jcode_env::var(key) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            crate::logging::warn(&format!(
                "Invalid serverless configuration {key}: value is not Unicode"
            ));
            None
        }
    }
}

/// Factory that constructs the `Provider` for a given tenant and provider name.
pub type ProviderFactory =
    Arc<dyn Fn(&TenantContext, &str) -> Result<Arc<dyn Provider>> + Send + Sync>;

/// Namespace a session ID by tenant so two tenants using the same session ID
/// never collide in the shared runtime's worker pool.
pub fn scoped_session_id(tenant_id: &TenantId, session_id: &str) -> String {
    format!("{}::{}", tenant_id.as_key(), session_id)
}

/// Verifies a user's Jcode account token against `https://api.jcode.sh/v1/me`
/// (or `JCODE_API_BASE` if configured) and returns their canonical `TenantId`.
/// Any valid Jcode account (including free tier) is accepted; inference uses
/// the user's own BYOK credentials imported into `jcode-auth-proxy`.
pub fn jcode_account_verifier() -> jcode_serverless::gateway::AccountVerifier {
    let client = reqwest::Client::new();
    let api_base = optional_env(crate::subscription_catalog::JCODE_API_BASE_ENV)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| crate::subscription_catalog::DEFAULT_JCODE_API_BASE.to_string());
    Arc::new(move |account_token| {
        let client = client.clone();
        let api_base = api_base.clone();
        Box::pin(async move {
            let me = crate::subscription_api::fetch_subscription_me_with(
                &client,
                &api_base,
                &account_token,
            )
            .await
            .map_err(|e| anyhow::anyhow!("Jcode account verification failed: {e}"))?;
            TenantId::remote(me.account_id)
        })
    })
}

/// Host-privileged tools that must never be exposed to multi-tenant serverless sessions.
pub const SERVERLESS_BLOCKED_TOOLS: &[&str] = &["selfdev", "desktop_selfdev", "debug_socket"];

/// Build a `Registry` safe for multi-tenant serverless execution (strips host-privileged
/// tools such as `selfdev`, `desktop_selfdev`, and `debug_socket`).
pub async fn serverless_registry(provider: Arc<dyn Provider>) -> Registry {
    let registry = Registry::new(provider).await;
    for tool in SERVERLESS_BLOCKED_TOOLS {
        registry.unregister(tool).await;
    }
    registry
        .register(
            "env".to_string(),
            Arc::new(crate::tool::env::EnvTool::new()),
        )
        .await;
    registry
}

/// Per-tenant BYOK provider that resolves the caller's own credential from the
/// out-of-process `jcode-auth-proxy` on each turn and calls the upstream model
/// API directly. The shared runtime holds ZERO static provider credentials.
struct ByokTenantProvider {
    proxy_endpoint: String,
    grant: String,
    provider_name: String,
    client: reqwest::Client,
    anthropic_url: String,
}

/// Maximum number of alternate vault slots (`<provider>#2`..) tried when the
/// primary credential is rate limited or out of quota.
const MAX_BYOK_ALTERNATES: usize = 8;

/// Vault slot names tried in order for a provider: the primary slot, then the
/// alternates the client imported as `<provider>#2`, `<provider>#3`, ...
fn byok_vault_slots(provider: &str) -> Vec<String> {
    std::iter::once(provider.to_string())
        .chain((2..=MAX_BYOK_ALTERNATES + 1).map(|n| format!("{provider}#{n}")))
        .collect()
}

/// Whether an upstream BYOK failure should rotate to the next vault account
/// (rate limit, usage exhaustion, or a dead credential).
fn byok_error_should_rotate(error: &anyhow::Error) -> bool {
    jcode_provider_core::classify_failover_error_message(&format!("{error:#}")).should_failover()
}

impl ByokTenantProvider {
    async fn fetch_secret_slot(&self, slot: &str) -> Result<String> {
        let url = format!(
            "{}/v1/vault/credential",
            self.proxy_endpoint.trim_end_matches('/')
        );
        let resp = self
            .client
            .get(&url)
            .header(jcode_serverless::auth_proxy::GRANT_HEADER, &self.grant)
            .header(jcode_serverless::auth_proxy::PROVIDER_HEADER, slot)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("auth proxy unreachable: {e}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            anyhow::bail!("no BYOK credential in AuthProxy for provider `{slot}` ({status})");
        }
        let val: serde_json::Value = resp.json().await?;
        val["secret"]
            .as_str()
            .map(String::from)
            .ok_or_else(|| anyhow::anyhow!("malformed AuthProxy credential response"))
    }
}

#[async_trait::async_trait]
impl Provider for ByokTenantProvider {
    async fn complete(
        &self,
        messages: &[crate::message::Message],
        tools: &[crate::message::ToolDefinition],
        system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        // Rotate across the tenant's imported accounts for this provider so
        // one exhausted or rate-limited account does not fail the turn.
        let mut last_error: Option<anyhow::Error> = None;
        for (index, slot) in byok_vault_slots(&self.provider_name).iter().enumerate() {
            let secret = match self.fetch_secret_slot(slot).await {
                Ok(secret) => secret,
                Err(error) if index == 0 => return Err(error),
                // No more alternates imported.
                Err(_) => break,
            };
            match self
                .complete_with_secret(&secret, messages, tools, system)
                .await
            {
                Ok(stream) => return Ok(stream),
                Err(error) if byok_error_should_rotate(&error) => {
                    crate::logging::warn(&format!(
                        "serverless BYOK slot {slot} unavailable, rotating: {error:#}"
                    ));
                    last_error = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no BYOK credential available")))
    }

    fn name(&self) -> &str {
        "serverless-byok"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            proxy_endpoint: self.proxy_endpoint.clone(),
            grant: self.grant.clone(),
            provider_name: self.provider_name.clone(),
            client: self.client.clone(),
            anthropic_url: self.anthropic_url.clone(),
        })
    }
}

impl ByokTenantProvider {
    async fn complete_with_secret(
        &self,
        secret: &str,
        messages: &[crate::message::Message],
        tools: &[crate::message::ToolDefinition],
        system: &str,
    ) -> Result<crate::provider::EventStream> {
        use crate::message::{ContentBlock, Role, StreamEvent};
        if self.provider_name.eq_ignore_ascii_case("openai") {
            let mut api_msgs = Vec::new();
            if !system.trim().is_empty() {
                api_msgs.push(serde_json::json!({"role": "system", "content": system}));
            }
            for m in messages {
                let role = match m.role {
                    Role::User => "user",
                    Role::Assistant => "assistant",
                };
                let text = m
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text, .. } => Some(text.as_str()),
                        ContentBlock::ToolResult { content, .. } => Some(content.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if !text.is_empty() {
                    api_msgs.push(serde_json::json!({"role": role, "content": text}));
                }
            }
            let body = serde_json::json!({
                "model": jcode_env::var("JCODE_SERVERLESS_OPENAI_MODEL").unwrap_or_else(|_| "gpt-4o-mini".to_string()),
                "messages": api_msgs,
            });
            let resp = self
                .client
                .post("https://api.openai.com/v1/chat/completions")
                .bearer_auth(secret)
                .json(&body)
                .send()
                .await?;
            if !resp.status().is_success() {
                let status = resp.status();
                let txt = resp
                    .text()
                    .await
                    .unwrap_or_else(|error| format!("<could not read error response: {error}>"));
                anyhow::bail!(
                    "OpenAI BYOK error ({status}): {}",
                    txt.trim()
                        .replace(secret, "[REDACTED]")
                        .replace(&self.grant, "[REDACTED]")
                );
            }
            let val: serde_json::Value = resp.json().await?;
            let text = val["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("")
                .to_string();
            let events: Vec<Result<StreamEvent>> = vec![
                Ok(StreamEvent::TextDelta(text)),
                Ok(StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".to_string()),
                }),
            ];
            return Ok(Box::pin(futures::stream::iter(events)));
        }

        // Default: Anthropic Messages API (supports both Claude OAuth `sk-ant-oat*` and API keys).
        let is_oauth = secret.starts_with("sk-ant-oat");
        let mut api_msgs = Vec::new();
        for m in messages {
            let role = match m.role {
                Role::User => "user",
                Role::Assistant => "assistant",
            };
            let mut blocks = Vec::new();
            for b in &m.content {
                match b {
                    ContentBlock::Text { text, .. } if !text.is_empty() => {
                        blocks.push(serde_json::json!({"type": "text", "text": text}));
                    }
                    ContentBlock::ToolUse {
                        id, name, input, ..
                    } => {
                        blocks.push(serde_json::json!({
                            "type": "tool_use",
                            "id": id,
                            "name": name,
                            "input": input,
                        }));
                    }
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } => {
                        blocks.push(serde_json::json!({
                            "type": "tool_result",
                            "tool_use_id": tool_use_id,
                            "content": content,
                            "is_error": is_error.unwrap_or(false),
                        }));
                    }
                    _ => {}
                }
            }
            if !blocks.is_empty() {
                api_msgs.push(serde_json::json!({"role": role, "content": blocks}));
            }
        }

        let mut system_blocks = Vec::new();
        if is_oauth {
            system_blocks.push(serde_json::json!({
                "type": "text",
                "text": "x-anthropic-billing-header: cc_version=2.1.280; cc_entrypoint=sdk-cli; cch=33f85;"
            }));
        }
        if !system.trim().is_empty() {
            system_blocks.push(serde_json::json!({"type": "text", "text": system}));
        }

        let api_tools: Vec<serde_json::Value> = tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.input_schema,
                })
            })
            .collect();

        let model = jcode_env::var("JCODE_SERVERLESS_ANTHROPIC_MODEL")
            .unwrap_or_else(|_| "claude-sonnet-4-6".to_string());
        let mut payload = serde_json::json!({
            "model": model,
            "max_tokens": 4096,
            "system": system_blocks,
            "messages": api_msgs,
        });
        if !api_tools.is_empty() {
            payload["tools"] = serde_json::Value::Array(api_tools);
        }

        let mut req = self
            .client
            .post(&self.anthropic_url)
            .header("anthropic-version", "2023-06-01")
            .json(&payload);
        if is_oauth {
            req = req
                .bearer_auth(secret)
                .header(
                    "User-Agent",
                    crate::provider::anthropic::CLAUDE_CLI_USER_AGENT,
                )
                .header("anthropic-beta", "oauth-2025-04-20")
                .header(
                    "x-client-request-id",
                    crate::provider::anthropic::new_oauth_request_id(),
                );
        } else {
            req = req.header("x-api-key", secret);
        }
        let resp = req.send().await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let txt = resp
                .text()
                .await
                .unwrap_or_else(|error| format!("<could not read error response: {error}>"));
            anyhow::bail!(
                "Anthropic BYOK error ({status}): {}",
                txt.trim()
                    .replace(secret, "[REDACTED]")
                    .replace(&self.grant, "[REDACTED]")
            );
        }
        let val: serde_json::Value = resp.json().await?;
        let mut events: Vec<Result<StreamEvent>> = Vec::new();
        if let Some(arr) = val["content"].as_array() {
            for item in arr {
                match item["type"].as_str() {
                    Some("text") => {
                        if let Some(t) = item["text"].as_str() {
                            events.push(Ok(StreamEvent::TextDelta(t.to_string())));
                        }
                    }
                    Some("tool_use") => {
                        let id = item["id"].as_str().unwrap_or("tool_1").to_string();
                        let name = item["name"].as_str().unwrap_or("").to_string();
                        let input = item["input"].to_string();
                        events.push(Ok(StreamEvent::ToolUseStart { id, name }));
                        events.push(Ok(StreamEvent::ToolInputDelta(input)));
                        events.push(Ok(StreamEvent::ToolUseEnd));
                    }
                    _ => {}
                }
            }
        }
        let stop_reason = val["stop_reason"].as_str().map(String::from);
        events.push(Ok(StreamEvent::MessageEnd { stop_reason }));
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

/// Default multi-tenant `ProviderFactory` that executes every turn strictly
/// using the tenant's own BYOK credential from `jcode-auth-proxy`.
pub fn byok_provider_factory() -> ProviderFactory {
    let client = reqwest::Client::new();
    Arc::new(move |ctx, provider_name| {
        let jcode_serverless::CredentialTransport::AuthProxy { endpoint, grant } = &ctx.transport
        else {
            anyhow::bail!("serverless turn missing AuthProxy transport");
        };
        Ok(Arc::new(ByokTenantProvider {
            proxy_endpoint: endpoint.clone(),
            grant: grant.expose().to_string(),
            provider_name: provider_name.to_string(),
            client: client.clone(),
            anthropic_url: "https://api.anthropic.com/v1/messages".to_string(),
        }))
    })
}

/// Start a `ServerlessGateway` backed by the real `Agent` loop and
/// reverse-connected `remote_exec` workers.
pub async fn start_agent_gateway(
    bind_addr: SocketAddr,
    storage_root: PathBuf,
    proxy_endpoint: String,
    signer: TenantGrantSigner,
    provider_factory: ProviderFactory,
) -> Result<ServerlessGateway> {
    let worker_attach: WorkerAttachHandler =
        Arc::new(|ctx, session_id, stream, workdir, env_name| {
            Box::pin(async move {
                let scoped = scoped_session_id(&ctx.tenant_id, &session_id);
                let (read_half, write_half) = stream.into_split();
                remote_exec::attach_named_session_worker_stream(
                    scoped,
                    env_name,
                    read_half,
                    write_half,
                    workdir.map(PathBuf::from),
                )
                .await;
            })
        });

    let turn_executor: TurnExecutor = Arc::new(move |ctx, session_id, req: TurnRequest| {
        let provider_factory = Arc::clone(&provider_factory);
        Box::pin(async move {
            let scoped = scoped_session_id(&ctx.tenant_id, &session_id);
            let provider = provider_factory(&ctx, &req.provider)?;
            let registry = serverless_registry(Arc::clone(&provider)).await;
            let mut session = Session::create(None, Some(format!("serverless:{session_id}")));
            session.id = scoped;
            conversation::restore(&ctx, &session_id, &req, &mut session)?;
            let mut agent = Agent::new_with_session(provider, registry, session, None);
            let result: TurnResult = conversation::execute(&mut agent).await?;
            Ok(result)
        })
    });

    let admin_token = optional_env("JCODE_ADMIN_TOKEN")
        .filter(|s| !s.trim().is_empty())
        .map(jcode_serverless::SecretString::new);

    let reload_handler: Option<jcode_serverless::gateway::ReloadHandler> =
        optional_env("JCODE_RELOAD_CMD")
            .filter(|s| !s.trim().is_empty())
            .map(|cmd| -> jcode_serverless::gateway::ReloadHandler {
                Arc::new(move |req| {
                    let cmd = cmd.clone();
                    Box::pin(async move {
                        let tag = req.release_tag.unwrap_or_else(|| "latest".to_string());
                        let url = req.download_url.as_deref().unwrap_or("");
                        jcode_env::tokio_command("sh")
                            .arg("-c")
                            .arg(&cmd)
                            .env("JCODE_RELEASE_TAG", &tag)
                            .env("JCODE_RELEASE_URL", url)
                            .spawn()?;
                        Ok(format!("spawned reload command for release `{tag}`"))
                    })
                })
            });

    ServerlessGateway::start_with_handlers(
        bind_addr,
        storage_root,
        proxy_endpoint,
        signer,
        GatewayHandlers {
            turn_executor: Some(turn_executor),
            worker_attach: Some(worker_attach),
            account_verifier: Some(jcode_account_verifier()),
            reload_handler,
            admin_token,
            max_turns_per_minute: None,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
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
    const ALTERNATE_SECRET: &str = "sk-alternate-regression-secret";
    const TEST_GRANT: &str = "tenant-grant-regression-secret";

    // One listener serves both protocols. Every expected request is checked in
    // order, and an unexpected request receives no response, failing the bounded
    // client timeout rather than accidentally reaching an external service.
    async fn byok_mock(
        steps: Vec<(&'static str, u16, String)>,
    ) -> (ByokTenantProvider, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            for (expected, status, body) in steps {
                let (mut socket, _) = listener.accept().await.unwrap();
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
                            if headers.starts_with("get ") {
                                assert!(headers.contains(TEST_GRANT));
                            } else {
                                assert!(headers.starts_with("post /v1/messages "));
                                assert!(!headers.contains(TEST_GRANT));
                            }
                            break;
                        }
                    }
                }
                socket.write_all(format!(
                    "HTTP/1.1 {status} Mock\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()
                ).as_bytes()).await.unwrap();
            }
        });
        (
            ByokTenantProvider {
                proxy_endpoint: endpoint.clone(),
                grant: TEST_GRANT.to_string(),
                provider_name: "anthropic".to_string(),
                client: reqwest::Client::builder()
                    .no_proxy()
                    .timeout(std::time::Duration::from_secs(3))
                    .build()
                    .unwrap(),
                anthropic_url: format!("{endpoint}/v1/messages"),
            },
            task,
        )
    }

    fn credential(secret: &str) -> String {
        serde_json::json!({"secret": secret}).to_string()
    }

    #[tokio::test]
    async fn byok_429_rotates_to_alternate_and_returns_events() {
        use futures::StreamExt;
        let (provider, server) = byok_mock(vec![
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
        assert!(matches!(events.next().await.unwrap().unwrap(),
            StreamEvent::TextDelta(text) if text == "alternate succeeded"));
        assert!(matches!(events.next().await.unwrap().unwrap(),
            StreamEvent::MessageEnd { stop_reason: Some(reason) } if reason == "end_turn"));
        assert!(events.next().await.is_none());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn byok_nonretryable_error_does_not_rotate_or_leak_secrets() {
        let (provider, server) = byok_mock(vec![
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
        let (provider, server) = byok_mock(vec![(
            "x-jcode-provider: anthropic\r\n",
            404,
            format!("{PRIMARY_SECRET} {TEST_GRANT}"),
        )])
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

    /// Mock provider that on turn 1 invokes `write` to create `marker.txt`,
    /// and on turn 2 echoes the tool result back as the assistant's reply.
    struct WriteToolProvider {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl Provider for WriteToolProvider {
        async fn complete(
            &self,
            messages: &[Message],
            _tools: &[ToolDefinition],
            _system: &str,
            _resume_session_id: Option<&str>,
        ) -> Result<EventStream> {
            let step = self.calls.fetch_add(1, Ordering::SeqCst);
            let events: Vec<Result<StreamEvent>> = if step == 0 {
                vec![
                    Ok(StreamEvent::ToolUseStart {
                        id: "call_write_1".to_string(),
                        name: "write".to_string(),
                    }),
                    Ok(StreamEvent::ToolInputDelta(
                        serde_json::json!({
                            "file_path": "marker.txt",
                            "content": "hello from reverse worker"
                        })
                        .to_string(),
                    )),
                    Ok(StreamEvent::ToolUseEnd),
                    Ok(StreamEvent::MessageEnd {
                        stop_reason: Some("tool_use".to_string()),
                    }),
                ]
            } else {
                let last_text = format!("done after {} messages", messages.len());
                vec![
                    Ok(StreamEvent::TextDelta(last_text)),
                    Ok(StreamEvent::MessageEnd {
                        stop_reason: Some("end_turn".to_string()),
                    }),
                ]
            };
            Ok(Box::pin(stream::iter(events)))
        }

        fn name(&self) -> &str {
            "mock-serverless"
        }

        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Self {
                calls: AtomicUsize::new(self.calls.load(Ordering::SeqCst)),
            })
        }
    }

    #[tokio::test]
    async fn gateway_turn_routes_agent_tools_over_reverse_connected_worker() {
        let storage_dir = tempfile::tempdir().unwrap();
        let local_workspace = tempfile::tempdir().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("reverse-worker-e2e-key"));
        let tenant = TenantId::remote("tenant-local").unwrap();
        let grant = signer.issue(&tenant, "anthropic", 60);

        let provider_factory: ProviderFactory = Arc::new(|_ctx, _provider| {
            Ok(Arc::new(WriteToolProvider {
                calls: AtomicUsize::new(0),
            }))
        });

        let gw = start_agent_gateway(
            "127.0.0.1:0".parse().unwrap(),
            storage_dir.path().to_path_buf(),
            "http://127.0.0.1:8787".to_string(),
            signer,
            provider_factory,
        )
        .await
        .unwrap();

        // 1. Local machine connects outbound to the remote gateway as the exec-worker.
        let gw_addr = gw.addr().to_string();
        let grant_str = grant.expose().to_string();
        let ws_path = local_workspace.path().to_path_buf();
        let worker_task = tokio::spawn(async move {
            let _ = remote_exec::connect_worker_to_gateway(
                &gw_addr,
                "s-reverse",
                &grant_str,
                Some(&ws_path),
            )
            .await;
        });

        // Wait briefly for the reverse worker handshake to register.
        let scoped = scoped_session_id(&tenant, "s-reverse");
        for _ in 0..50 {
            if remote_exec::has_remote_worker(&scoped) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            remote_exec::has_remote_worker(&scoped),
            "reverse worker did not attach"
        );

        // 2. Send a live turn to /v1/sessions/s-reverse/turn.
        let body = r#"{"prompt":"create marker.txt","provider":"anthropic"}"#;
        let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
        let req = format!(
            "POST /v1/sessions/s-reverse/turn HTTP/1.1\r\nHost: localhost\r\n{}: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            jcode_serverless::auth_proxy::GRANT_HEADER,
            grant.expose(),
            body.len()
        );
        sock.write_all(req.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
        let mut resp = String::new();
        sock.read_to_string(&mut resp).await.unwrap();

        assert!(
            resp.contains("200 OK"),
            "unexpected gateway response: {resp}"
        );
        assert!(
            resp.contains("done after"),
            "expected agent reply in response: {resp}"
        );

        // 3. Verify the tool actually ran on the local machine's workspace!
        let written = std::fs::read_to_string(local_workspace.path().join("marker.txt")).unwrap();
        assert_eq!(written, "hello from reverse worker");

        remote_exec::unregister_session_worker(&scoped).await;
        worker_task.abort();
    }

    #[tokio::test]
    async fn multi_tenant_concurrent_reverse_workers_and_turns_are_strictly_isolated() {
        let storage_dir = tempfile::tempdir().unwrap();
        let ws_a = tempfile::tempdir().unwrap();
        let ws_b = tempfile::tempdir().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("multi-tenant-e2e-key"));
        let tenant_a = TenantId::remote("tenant-alpha").unwrap();
        let tenant_b = TenantId::remote("tenant-beta").unwrap();
        let grant_a = signer.issue(&tenant_a, "anthropic", 60);
        let grant_b = signer.issue(&tenant_b, "anthropic", 60);

        struct TenantTaggedWriteProvider {
            tenant: String,
            calls: AtomicUsize,
        }

        #[async_trait]
        impl Provider for TenantTaggedWriteProvider {
            async fn complete(
                &self,
                _messages: &[Message],
                _tools: &[ToolDefinition],
                _system: &str,
                _resume_session_id: Option<&str>,
            ) -> Result<EventStream> {
                let step = self.calls.fetch_add(1, Ordering::SeqCst);
                let events: Vec<Result<StreamEvent>> = if step == 0 {
                    vec![
                        Ok(StreamEvent::ToolUseStart {
                            id: format!("call_{}", self.tenant),
                            name: "write".to_string(),
                        }),
                        Ok(StreamEvent::ToolInputDelta(
                            serde_json::json!({
                                "file_path": "tenant.txt",
                                "content": format!("owned-by-{}", self.tenant)
                            })
                            .to_string(),
                        )),
                        Ok(StreamEvent::ToolUseEnd),
                        Ok(StreamEvent::MessageEnd {
                            stop_reason: Some("tool_use".to_string()),
                        }),
                    ]
                } else {
                    vec![
                        Ok(StreamEvent::TextDelta(format!("ok-{}", self.tenant))),
                        Ok(StreamEvent::MessageEnd {
                            stop_reason: Some("end_turn".to_string()),
                        }),
                    ]
                };
                Ok(Box::pin(stream::iter(events)))
            }

            fn name(&self) -> &str {
                "mock-multi-tenant"
            }

            fn fork(&self) -> Arc<dyn Provider> {
                Arc::new(Self {
                    tenant: self.tenant.clone(),
                    calls: AtomicUsize::new(self.calls.load(Ordering::SeqCst)),
                })
            }
        }

        let provider_factory: ProviderFactory = Arc::new(|ctx, _provider| {
            Ok(Arc::new(TenantTaggedWriteProvider {
                tenant: ctx.tenant_id.as_key().to_string(),
                calls: AtomicUsize::new(0),
            }))
        });

        let gw = start_agent_gateway(
            "127.0.0.1:0".parse().unwrap(),
            storage_dir.path().to_path_buf(),
            "http://127.0.0.1:8787".to_string(),
            signer,
            provider_factory,
        )
        .await
        .unwrap();

        // Both tenants attach reverse workers using the SAME session ID `s-shared`.
        let gw_addr = gw.addr().to_string();
        let ga = grant_a.expose().to_string();
        let gb = grant_b.expose().to_string();
        let pa = ws_a.path().to_path_buf();
        let pb = ws_b.path().to_path_buf();
        let wa = tokio::spawn({
            let gw_addr = gw_addr.clone();
            async move {
                let _ =
                    remote_exec::connect_worker_to_gateway(&gw_addr, "s-shared", &ga, Some(&pa))
                        .await;
            }
        });
        let wb = tokio::spawn(async move {
            let _ =
                remote_exec::connect_worker_to_gateway(&gw_addr, "s-shared", &gb, Some(&pb)).await;
        });

        let scoped_a = scoped_session_id(&tenant_a, "s-shared");
        let scoped_b = scoped_session_id(&tenant_b, "s-shared");
        for _ in 0..50 {
            if remote_exec::has_remote_worker(&scoped_a)
                && remote_exec::has_remote_worker(&scoped_b)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(remote_exec::has_remote_worker(&scoped_a));
        assert!(remote_exec::has_remote_worker(&scoped_b));

        async fn post_turn(addr: SocketAddr, grant: &str, body: &str) -> String {
            let mut sock = TcpStream::connect(addr).await.unwrap();
            let req = format!(
                "POST /v1/sessions/s-shared/turn HTTP/1.1\r\nHost: localhost\r\n{}: {grant}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                jcode_serverless::auth_proxy::GRANT_HEADER,
                body.len()
            );
            sock.write_all(req.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
            let mut resp = String::new();
            sock.read_to_string(&mut resp).await.unwrap();
            resp
        }

        let (resp_a, resp_b) = tokio::join!(
            post_turn(
                gw.addr(),
                grant_a.expose(),
                r#"{"prompt":"write A","provider":"anthropic"}"#,
            ),
            post_turn(
                gw.addr(),
                grant_b.expose(),
                r#"{"prompt":"write B","provider":"anthropic"}"#,
            ),
        );

        assert!(
            resp_a.contains("200 OK") && resp_a.contains("ok-tenant-alpha"),
            "{resp_a}"
        );
        assert!(!resp_a.contains("tenant-beta"), "{resp_a}");
        assert!(
            resp_b.contains("200 OK") && resp_b.contains("ok-tenant-beta"),
            "{resp_b}"
        );
        assert!(!resp_b.contains("tenant-alpha"), "{resp_b}");

        assert_eq!(
            std::fs::read_to_string(ws_a.path().join("tenant.txt")).unwrap(),
            "owned-by-tenant-alpha"
        );
        assert_eq!(
            std::fs::read_to_string(ws_b.path().join("tenant.txt")).unwrap(),
            "owned-by-tenant-beta"
        );

        remote_exec::unregister_session_worker(&scoped_a).await;
        remote_exec::unregister_session_worker(&scoped_b).await;
        wa.abort();
        wb.abort();
    }

    #[tokio::test]
    async fn serverless_gateway_never_exposes_selfdev_tools() {
        let provider: Arc<dyn Provider> = Arc::new(WriteToolProvider {
            calls: AtomicUsize::new(0),
        });
        let registry = serverless_registry(provider).await;
        let names = registry.tool_names().await;
        for blocked in SERVERLESS_BLOCKED_TOOLS {
            assert!(
                !names.iter().any(|n| n == blocked),
                "{blocked} must never be registered in serverless runtime: {names:?}"
            );
        }
    }
}
