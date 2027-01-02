//! Grok Build (Grok CLI subscription) provider over direct HTTPS.
//!
//! Requests go straight to the Grok CLI chat proxy
//! (`https://cli-chat-proxy.grok.com/v1`, OpenAI-compatible chat completions)
//! using the Grok CLI OIDC session from `$GROK_HOME/auth.json` /
//! `~/.grok/auth.json`, presenting the official Grok CLI client identity (see
//! `jcode_base::auth::grok_build`). No `grok` subprocess is ever launched.
//!
//! Streaming, request building, and SSE parsing reuse the OpenAI-compatible
//! runtime. Jcode owns tool execution. This wrapper adds the Grok Build route
//! identity, model selection, and a single refresh-and-retry on HTTP 401.
//!
//! Actual response model attribution is forwarded unchanged from the shared
//! OpenAI-compatible parser's upstream `model` field. When the proxy omits
//! that field, attribution remains unresolved. The selected model and catalog
//! must never be used to synthesize `StreamEvent::ResolvedModel`.
#![deny(unsafe_code)]

use anyhow::{Result, bail};
use async_trait::async_trait;
use futures::{Stream, StreamExt};
use jcode_message_types::{Message, StreamEvent, ToolDefinition};
use jcode_provider_core::{EventStream, ModelCatalogRefreshSummary, ModelRoute, Provider};
use jcode_provider_openrouter_runtime::{GROK_BUILD_MODELS, OpenRouterProvider};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};

/// Last-resort default when the catalog has no recognizable flagship.
pub const DEFAULT_MODEL: &str = "grok-4.6";

/// Offline fallback only. Fresh providers can follow their own cached or
/// live subscription catalog until the first request.
pub fn default_model() -> String {
    jcode_base::auth::lifecycle::preferred_model_for_provider("grok-build", GROK_BUILD_MODELS)
        .unwrap_or_else(|| DEFAULT_MODEL.to_string())
}
const ROUTE_PREFIX: &str = "grok-build:";
/// Stable route api_method (kept for saved sessions and `/model` routing).
pub const ROUTE_API_METHOD: &str = "grok-build-acp";

#[derive(Clone)]
pub struct GrokBuildProvider {
    inner: Arc<dyn Provider>,
}

impl GrokBuildProvider {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(OpenRouterProvider::new_automatic_grok_build_subscription(
                &default_model(),
            )),
        }
    }

    pub fn with_model(model: &str) -> Self {
        Self {
            inner: Arc::new(OpenRouterProvider::new_grok_build_subscription(
                normalize_model(model).unwrap_or(DEFAULT_MODEL),
            )),
        }
    }
}

impl Default for GrokBuildProvider {
    fn default() -> Self {
        Self::new()
    }
}

fn normalize_model(model: &str) -> Option<&str> {
    let model = model.trim();
    let model = model.strip_prefix(ROUTE_PREFIX).unwrap_or(model).trim();
    (!model.is_empty()).then_some(model)
}

/// Whether an error from the chat proxy means the bearer token was rejected.
fn is_unauthorized_text(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("status: 401")
        || (text.contains("401")
            && (text.contains("unauthorized")
                || text.contains("invalid or expired credentials")
                || text.contains("unauthenticated")))
}

fn is_unauthorized_item(item: &Result<StreamEvent>) -> bool {
    match item {
        Err(error) => is_unauthorized_text(&format!("{error:#}")),
        Ok(StreamEvent::Error { message, .. }) => is_unauthorized_text(message),
        _ => false,
    }
}

/// Emits the inner stream, but if the first error is a 401 before any model
/// output, forces a token refresh and replays the request once.
struct AuthRetryStream {
    inner: EventStream,
    retry: Option<Box<dyn FnOnce() -> RetryFuture + Send>>,
    pending: Option<RetryFuture>,
    saw_output: bool,
}

type RetryFuture = Pin<Box<dyn Future<Output = Result<EventStream>> + Send>>;

fn produces_output(event: &StreamEvent) -> bool {
    matches!(
        event,
        StreamEvent::TextDelta(_)
            | StreamEvent::TextSuffixReplace { .. }
            | StreamEvent::ThinkingDelta(_)
            | StreamEvent::ToolUseStart { .. }
            | StreamEvent::ToolInputDelta(_)
    )
}

impl Stream for AuthRetryStream {
    type Item = Result<StreamEvent>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(pending) = this.pending.as_mut() {
                match pending.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Ok(stream)) => {
                        this.pending = None;
                        this.inner = stream;
                    }
                    Poll::Ready(Err(error)) => {
                        this.pending = None;
                        return Poll::Ready(Some(Err(error)));
                    }
                }
            }
            match this.inner.poll_next_unpin(cx) {
                Poll::Ready(Some(item)) => {
                    if !this.saw_output
                        && is_unauthorized_item(&item)
                        && let Some(retry) = this.retry.take()
                    {
                        this.pending = Some(retry());
                        continue;
                    }
                    if let Ok(event) = &item
                        && produces_output(event)
                    {
                        this.saw_output = true;
                    }
                    return Poll::Ready(Some(item));
                }
                other => return other,
            }
        }
    }
}

#[async_trait]
impl Provider for GrokBuildProvider {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
        resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        // The proxy sends full history. The local transport still needs the
        // resume marker to distinguish a restored session from a fresh one.
        let first = self
            .inner
            .complete(messages, tools, system, resume_session_id)
            .await;
        let provider = self.clone();
        let messages = messages.to_vec();
        let tools = tools.to_vec();
        let system = system.to_string();
        let retry = move || -> RetryFuture {
            Box::pin(async move {
                jcode_base::auth::grok_build::bearer_token(true).await?;
                provider
                    .inner
                    .complete(&messages, &tools, &system, None)
                    .await
            })
        };
        let inner = match first {
            Ok(stream) => stream,
            // Already retried once: return the replayed stream as-is.
            Err(error) if is_unauthorized_text(&format!("{error:#}")) => return retry().await,
            Err(error) => return Err(error),
        };
        Ok(Box::pin(AuthRetryStream {
            inner,
            retry: Some(Box::new(retry)),
            pending: None,
            saw_output: false,
        }))
    }

    fn name(&self) -> &str {
        "grok-build"
    }

    fn display_name(&self) -> String {
        "Grok Build".to_string()
    }

    fn model(&self) -> String {
        self.inner.model()
    }

    fn catalog_default_pending(&self) -> bool {
        self.inner.catalog_default_pending()
    }

    fn mark_catalog_default_for(&self, model: &str) {
        if let Some(model) = normalize_model(model) {
            self.inner.mark_catalog_default_for(model);
        }
    }

    fn set_model(&self, model: &str) -> Result<()> {
        let Some(model) = normalize_model(model) else {
            bail!("Grok Build model cannot be empty");
        };
        self.inner.set_model(model)
    }

    fn available_models_display(&self) -> Vec<String> {
        self.inner.available_models_display()
    }

    fn available_models_for_switching(&self) -> Vec<String> {
        self.available_models_display()
    }

    fn model_routes(&self) -> Vec<ModelRoute> {
        self.available_models_display()
            .into_iter()
            .map(|model| ModelRoute {
                model,
                provider: "Grok Build".to_string(),
                api_method: ROUTE_API_METHOD.to_string(),
                available: true,
                detail: "Grok Build subscription via the Grok CLI chat proxy (HTTPS)".to_string(),
                usage: None,
                cheapness: None,
            })
            .collect()
    }

    async fn prefetch_models(&self) -> Result<()> {
        match self.inner.prefetch_models().await {
            Err(error) if is_unauthorized_text(&format!("{error:#}")) => {
                jcode_base::auth::grok_build::bearer_token(true).await?;
                self.inner.prefetch_models().await
            }
            result => result,
        }
    }

    async fn refresh_model_catalog(&self) -> Result<ModelCatalogRefreshSummary> {
        match self.inner.refresh_model_catalog().await {
            Err(error) if is_unauthorized_text(&format!("{error:#}")) => {
                jcode_base::auth::grok_build::bearer_token(true).await?;
                self.inner.refresh_model_catalog().await
            }
            result => result,
        }
    }

    fn active_auth_method_label(&self) -> Option<&'static str> {
        Some("Grok Build subscription login")
    }

    fn handles_tools_internally(&self) -> bool {
        false
    }

    fn supports_compaction(&self) -> bool {
        true
    }

    fn supports_image_input(&self) -> bool {
        self.inner.supports_image_input()
    }

    fn context_window(&self) -> usize {
        self.inner.context_window()
    }

    fn transport(&self) -> Option<String> {
        Some("HTTPS (SSE)".to_string())
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            inner: self.inner.fork(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn live_catalog_reaches_grok_picker_and_force_refresh_preserves_cache_on_failure() {
        use jcode_base::env::EnvVarGuard;
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let _lock = PROCESS_STATE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fake_grok_home();
        let _home = EnvVarGuard::set("JCODE_HOME", &home);
        let _grok_home = EnvVarGuard::set("GROK_HOME", &home);
        let _deploy = EnvVarGuard::remove("GROK_DEPLOYMENT_KEY");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let _base = EnvVarGuard::set(
            jcode_base::auth::grok_build::CLI_CHAT_PROXY_BASE_URL_ENV,
            format!("http://{address}/v1"),
        );
        let server = std::thread::spawn(move || {
            for (status, body) in [
                (
                    "200 OK",
                    r#"{"data":[{"model":"grok-4.6"},{"model":"grok-4.7","context_window":700000}]}"#,
                ),
                (
                    "200 OK",
                    r#"{"data":[
                        {"model":"grok-4.7"},{"model":"grok-99.9"},
                        {"model":"grok-100-fast"},{"model":"grok-100-code"},
                        {"model":"grok-101","hidden":true},
                        {"id":"menu-entry","model":"grok-99.10","contextWindow":900000}
                    ]}"#,
                ),
                ("503 Service Unavailable", r#"{"error":"temporary outage"}"#),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut request = [0; 8192];
                let count = stream.read(&mut request).unwrap();
                assert!(String::from_utf8_lossy(&request[..count]).starts_with("GET /v1/models "));
                write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let provider = GrokBuildProvider::new();
                assert_eq!(provider.model(), default_model());
                let automatic = provider.fork();
                let pinned = provider.fork();
                pinned.set_model(DEFAULT_MODEL).unwrap();
                provider.prefetch_models().await.unwrap();
                assert_eq!(provider.model(), "grok-4.7");
                automatic.prefetch_models().await.unwrap();
                assert_eq!(automatic.model(), "grok-4.7");
                assert!(
                    provider
                        .available_models_for_switching()
                        .contains(&"grok-4.7".into())
                );
                assert!(
                    provider
                        .model_routes()
                        .iter()
                        .any(|route| route.model == "grok-4.7"
                            && route.api_method == ROUTE_API_METHOD)
                );
                let restored = GrokBuildProvider::with_model("grok-build:grok-4.7").fork();
                assert_eq!(provider.context_window(), 700_000);

                // A release not known to this binary must be discovered even while the
                // existing cache is fresh. Never turn this into a static allowlist test.
                provider.refresh_model_catalog().await.unwrap();
                assert_eq!(provider.model(), "grok-99.10");
                assert_eq!(provider.context_window(), 900_000);
                assert!(
                    provider
                        .model_routes()
                        .iter()
                        .any(|route| route.model == "grok-99.10")
                );
                assert_eq!(GrokBuildProvider::new().model(), "grok-99.10");
                for (fork, expected) in [
                    (automatic, "grok-99.10"),
                    (pinned, DEFAULT_MODEL),
                    (restored, "grok-4.7"),
                ] {
                    fork.prefetch_models().await.unwrap();
                    assert_eq!(fork.model(), expected);
                    assert!(
                        fork.available_models_for_switching()
                            .contains(&"grok-99.10".into())
                    );
                }
                assert!(provider.refresh_model_catalog().await.is_err());
                assert_eq!(provider.model(), "grok-99.10");
                assert!(
                    provider
                        .available_models_for_switching()
                        .contains(&"grok-99.10".into())
                );
            });
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn model_selection_strips_route_prefix_and_rejects_empty() {
        let _lock = PROCESS_STATE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let provider = GrokBuildProvider::new();
        provider.set_model("grok-build:grok-4.5").unwrap();
        assert_eq!(provider.model(), "grok-4.5");
        provider.set_model("grok-code-fast-1").unwrap();
        assert_eq!(provider.model(), "grok-code-fast-1");
        assert!(provider.set_model("grok-build:").is_err());
        assert!(provider.set_model("  ").is_err());
        assert_eq!(
            GrokBuildProvider::with_model("grok-build:grok-4.5").model(),
            "grok-4.5"
        );
    }

    #[test]
    fn routes_keep_stable_ids_and_jcode_owns_tools() {
        let _lock = PROCESS_STATE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let provider = GrokBuildProvider::with_model(DEFAULT_MODEL);
        let routes = provider.model_routes();
        assert!(routes.iter().any(|route| route.model == "grok-4.6"));
        assert!(
            routes
                .iter()
                .all(|route| route.api_method == ROUTE_API_METHOD)
        );
        assert_eq!(
            jcode_provider_core::ModelRouteApiMethod::parse(ROUTE_API_METHOD),
            jcode_provider_core::ModelRouteApiMethod::GrokBuild
        );
        assert!(!provider.handles_tools_internally());
        assert!(provider.supports_compaction());
        assert_eq!(provider.name(), "grok-build");
        assert_eq!(provider.context_window(), 500_000);
        let fork = provider.fork();
        assert_eq!(fork.model(), provider.model());
    }

    /// Serializes tests that rewrite process-wide state (env overlay, cwd).
    static PROCESS_STATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct ChatProxyCapture {
        requests: Vec<String>,
        items: Vec<String>,
    }

    fn unique_temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jcode-grok-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fake_grok_home() -> std::path::PathBuf {
        let grok_home = unique_temp_dir("home");
        std::fs::write(
            grok_home.join("auth.json"),
            format!(
                r#"{{"https://auth.x.ai::{}": {{"key":"oidc-access","auth_mode":"oidc","expires_at":"2999-01-01T00:00:00Z"}}}}"#,
                jcode_base::auth::grok_build::OAUTH_CLIENT_ID
            ),
        )
        .unwrap();
        grok_home
    }

    /// Run one real `GrokBuildProvider::complete` turn against a local fake of
    /// the Grok CLI chat proxy and return every POSTed request plus the turn's
    /// stream items. `before_turn` runs with the env overlay in place.
    fn run_turn_against_fake_chat_proxy(
        messages: &[Message],
        resume_session_id: Option<&str>,
        before_turn: impl FnOnce(),
    ) -> ChatProxyCapture {
        use jcode_base::env::EnvVarGuard;
        use std::io::{Read, Write};

        let _lock = PROCESS_STATE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let grok_home = fake_grok_home();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                stream
                    .set_read_timeout(Some(std::time::Duration::from_millis(500)))
                    .unwrap();
                let mut raw = Vec::new();
                let mut buf = [0u8; 65536];
                // Read headers plus the full Content-Length body.
                loop {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&buf[..n]),
                    }
                    let text = String::from_utf8_lossy(&raw);
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|value| value.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if body.len() >= length {
                            break;
                        }
                    }
                }
                let request = String::from_utf8_lossy(&raw).to_string();
                let (content_type, body) = if request.starts_with("GET ") {
                    (
                        "application/json",
                        r#"{"data":[{"model":"grok-4.6","context_window":500000}]}"#.to_string(),
                    )
                } else {
                    let _ = tx.send(request);
                    (
                        "text/event-stream",
                        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
                            .to_string(),
                    )
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let _home = EnvVarGuard::set("GROK_HOME", &grok_home);
        let _deploy = EnvVarGuard::remove("GROK_DEPLOYMENT_KEY");
        let _base = EnvVarGuard::set(
            jcode_base::auth::grok_build::CLI_CHAT_PROXY_BASE_URL_ENV,
            format!("http://{address}/v1"),
        );
        before_turn();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let items = runtime.block_on(async {
            let provider = GrokBuildProvider::with_model("grok-4.6");
            let stream = provider
                .complete(messages, &[], "JCODE SYSTEM PROMPT", resume_session_id)
                .await
                .expect("Grok Build turn must start");
            stream
                .map(|item| match item {
                    Ok(event) => format!("{event:?}"),
                    Err(error) => format!("ERROR: {error:#}"),
                })
                .collect::<Vec<_>>()
                .await
        });
        let requests = rx.try_iter().collect();
        let _ = std::fs::remove_dir_all(&grok_home);
        ChatProxyCapture { requests, items }
    }

    fn request_body(request: &str) -> serde_json::Value {
        serde_json::from_str(request.split_once("\r\n\r\n").expect("body").1).expect("json body")
    }

    fn tool_round_trip_history() -> Vec<Message> {
        let task = "Print degrees from local BE /api/v2/basic";
        vec![
            Message::user(task),
            Message {
                role: jcode_message_types::Role::Assistant,
                content: vec![jcode_message_types::ContentBlock::ToolUse {
                    id: "call_degrees".into(),
                    name: "bash".into(),
                    input: serde_json::json!({"command": "curl localhost:1424/api/v2/basic"}),
                    thought_signature: None,
                }]
                .into(),
                timestamp: None,
                tool_duration_ms: None,
            },
            Message::tool_result("call_degrees", "{\"degrees\": 21.5}", false),
        ]
    }

    /// Regression for #1300. The removed ACP bridge turned the latest
    /// user-role message (a `tool_result`) plus the system dump into a fresh
    /// Grok `<user_query>`, so every tool completion restarted the last task.
    /// The chat proxy turn must hand the tool output back as a `tool` message
    /// answering the assistant's call, with the task stated exactly once and
    /// the system prompt only in the system slot.
    #[test]
    fn tool_completion_continues_the_turn_instead_of_restating_the_task() {
        let capture = run_turn_against_fake_chat_proxy(&tool_round_trip_history(), None, || {});
        assert_eq!(capture.requests.len(), 1, "{:?}", capture.requests);
        let body = request_body(&capture.requests[0]);
        let messages = body["messages"].as_array().expect("messages");
        let roles: Vec<_> = messages
            .iter()
            .map(|message| message["role"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(roles, ["system", "user", "assistant", "tool"], "{body:#}");
        assert_eq!(
            messages[2]["tool_calls"][0]["id"], "call_degrees",
            "{body:#}"
        );
        assert_eq!(messages[3]["tool_call_id"], "call_degrees", "{body:#}");
        assert!(
            messages[3]["content"]
                .to_string()
                .contains("degrees\\\": 21.5"),
            "{body:#}"
        );
        let wire = body.to_string();
        assert_eq!(
            wire.matches("Print degrees from local BE").count(),
            1,
            "the task must not be re-sent as a new prompt: {body:#}"
        );
        assert_eq!(wire.matches("JCODE SYSTEM PROMPT").count(), 1, "{body:#}");
        assert!(
            messages[0]["content"]
                .to_string()
                .contains("JCODE SYSTEM PROMPT")
        );
        assert!(
            capture.items.iter().all(|item| !item.starts_with("ERROR")),
            "{:?}",
            capture.items
        );
    }

    /// Regression for #1298. The removed ACP bridge resumed Grok sessions
    /// with `session/resume` keyed by the daemon's current directory, so a cwd
    /// change made Grok look in the wrong `~/.grok/sessions/<cwd>` folder and
    /// fail with FS_NOT_FOUND. Turns are now stateless: a stale resume id from
    /// another workspace, a new cwd and an empty Grok session store must still
    /// produce a normal turn that carries the full history.
    #[test]
    fn turn_after_cwd_drift_ignores_stale_grok_session_and_sends_full_history() {
        let original_cwd = std::env::current_dir().unwrap();
        let drifted_cwd = unique_temp_dir("drifted-cwd");
        let mut history = tool_round_trip_history();
        history.push(Message::assistant_text("It is 21.5 degrees."));
        history.push(Message::user("and in fahrenheit?"));
        let capture = run_turn_against_fake_chat_proxy(
            &history,
            Some("grok-session-from-/mnt/c/Users/HASAKI"),
            || std::env::set_current_dir(&drifted_cwd).unwrap(),
        );
        std::env::set_current_dir(&original_cwd).unwrap();
        let _ = std::fs::remove_dir_all(&drifted_cwd);

        assert!(
            capture.items.iter().all(|item| !item.starts_with("ERROR")
                && !item.contains("FS_NOT_FOUND")
                && !item.contains("session/resume")),
            "{:?}",
            capture.items
        );
        assert!(
            capture.items.iter().any(|item| item.contains("ok")),
            "{:?}",
            capture.items
        );
        assert_eq!(capture.requests.len(), 1, "{:?}", capture.requests);
        let request = &capture.requests[0];
        assert!(
            request.starts_with("POST /v1/chat/completions "),
            "{request}"
        );
        assert!(!request.contains("session/resume"), "{request}");
        let body = request_body(request);
        let roles: Vec<_> = body["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .map(|message| message["role"].as_str().unwrap_or_default().to_string())
            .collect();
        assert_eq!(
            roles,
            ["system", "user", "assistant", "tool", "assistant", "user"],
            "{body:#}"
        );
        let wire = body.to_string();
        assert!(wire.contains("Print degrees from local BE"), "{body:#}");
        assert!(wire.contains("and in fahrenheit?"), "{body:#}");
    }

    #[test]
    fn catalog_offers_grok_4_7_and_defaults_to_it() {
        assert!(GROK_BUILD_MODELS.contains(&"grok-4.7"));
        assert_eq!(default_model(), "grok-4.7");
        assert_eq!(GrokBuildProvider::new().model(), "grok-4.7");

        let on_older_model = GrokBuildProvider::with_model("grok-4.5");
        assert!(
            on_older_model
                .model_routes()
                .iter()
                .any(|route| route.model == "grok-4.7")
        );
    }

    #[test]
    fn classifies_proxy_401_messages() {
        assert!(is_unauthorized_text(
            "OpenAI-compatible chat request failed\n  status: 401 Unauthorized\n  response: {}"
        ));
        assert!(is_unauthorized_text(
            "HTTP 401: Invalid or expired credentials (auth_kind=bearer, x_xai_token_auth=xai-grok-cli)"
        ));
        assert!(!is_unauthorized_text("status: 429 Too Many Requests"));
        assert!(!is_unauthorized_text("processed 401 tokens"));
    }

    fn stream_of(items: Vec<Result<StreamEvent>>) -> EventStream {
        Box::pin(futures::stream::iter(items))
    }

    #[tokio::test]
    async fn resolved_model_is_forwarded_without_request_inference() {
        let stream = AuthRetryStream {
            inner: stream_of(vec![
                Ok(StreamEvent::ResolvedModel {
                    model: "grok-actual-upstream".into(),
                }),
                Ok(StreamEvent::TextDelta("hello".into())),
            ]),
            retry: None,
            pending: None,
            saw_output: false,
        };
        let items: Vec<_> = stream.collect().await;
        assert!(matches!(&items[0], Ok(StreamEvent::ResolvedModel { model })
            if model == "grok-actual-upstream"));
        let stream = AuthRetryStream {
            inner: stream_of(vec![Ok(StreamEvent::TextDelta("hello".into()))]),
            retry: None,
            pending: None,
            saw_output: false,
        };
        let items: Vec<_> = stream.collect().await;
        assert!(
            !items
                .iter()
                .any(|item| matches!(item, Ok(StreamEvent::ResolvedModel { .. })))
        );
    }

    #[tokio::test]
    async fn retries_once_on_401_before_output() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let stream = AuthRetryStream {
            inner: stream_of(vec![Err(anyhow::anyhow!("status: 401 Unauthorized"))]),
            retry: Some(Box::new(move || -> RetryFuture {
                counter.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(stream_of(vec![Ok(StreamEvent::TextDelta("hi".into()))])) })
            })),
            pending: None,
            saw_output: false,
        };
        let items: Vec<_> = stream.collect().await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(items.len(), 1);
        assert!(matches!(&items[0], Ok(StreamEvent::TextDelta(text)) if text == "hi"));
    }

    #[tokio::test]
    async fn does_not_retry_after_output_or_twice() {
        let stream = AuthRetryStream {
            inner: stream_of(vec![
                Ok(StreamEvent::TextDelta("partial".into())),
                Err(anyhow::anyhow!("status: 401 Unauthorized")),
            ]),
            retry: Some(Box::new(|| -> RetryFuture { panic!("must not retry") })),
            pending: None,
            saw_output: false,
        };
        let items: Vec<_> = stream.collect().await;
        assert_eq!(items.len(), 2);
        assert!(items[1].is_err());

        let stream = AuthRetryStream {
            inner: stream_of(vec![Err(anyhow::anyhow!("status: 401 Unauthorized"))]),
            retry: Some(Box::new(|| -> RetryFuture {
                Box::pin(async { Ok(stream_of(vec![Err(anyhow::anyhow!("status: 401 again"))])) })
            })),
            pending: None,
            saw_output: false,
        };
        let items: Vec<_> = stream.collect().await;
        assert_eq!(items.len(), 1);
        assert!(items[0].is_err());
    }
}
