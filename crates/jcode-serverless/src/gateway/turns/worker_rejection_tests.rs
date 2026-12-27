//! Released native workers report HTTP errors as text, not typed status codes.
use super::*;
use jcode_provider_core::models::LOCAL_CHAT_MODEL_REQUIRED;
use jcode_provider_core::recovery::{HOSTED_NO_REPLAY, TurnStop, turn_stop};

fn compatible(endpoint: &str, status: &str, body: &str) -> String {
    format!(
        "OpenAI-compatible chat request failed\n  endpoint: {endpoint}\n  model: private-model\n  auth: private-auth\n  status: {status}\n  response: {body}\nHint: check network connectivity, DNS/TLS."
    )
}

const OPENROUTER: &str = "https://openrouter.ai/api/v1/chat/completions";
const NVIDIA: &str = "https://integrate.api.nvidia.com/v1/chat/completions";
const LEGACY_BEDROCK: &str = "Bedrock request failed. Check AWS credentials, region, model access, and IAM permissions. Original error: DispatchFailure(DispatchFailure { source: ConnectorError { kind: Other(None), source: CredentialsNotLoaded(CredentialsNotLoaded { source: private-profile-429 }), connection: Unknown } })";
const COPILOT_INTEGRATOR: &str = r#"Copilot API error (HTTP 400 Bad Request): {"error":{"message":"The requested model is not available for integrator \"vscode-chat\". Verify the correct Copilot-Integration-Id header is being sent.","code":"model_not_available_for_integrator","param":"model","type":"invalid_request_error"}}"#;
const COPILOT_EXCHANGE: &str = "No tokens/providers left: no usable provider right now. Anthropic/OpenAI usage may be exhausted and GitHub Copilot is not authenticated or currently unavailable. Details: GitHub Copilot: Copilot token exchange failed (HTTP 401 Unauthorized): { Use `/usage` to check limits and `/login <provider>` to re-authenticate.";
const MULTIMODAL_DISABLED: &str = "Received multimodal data but multimodal processing is not enabled. Use --enable-multimodal flag to enable multimodal processing.";

#[tokio::test]
async fn legacy_copilot_integrator_rejection_is_a_model_choice_conflict() {
    assert_worker_rejection(COPILOT_INTEGRATOR, "409 Conflict", "/refresh-model-list").await;
    let private = COPILOT_INTEGRATOR.replace("vscode-chat", "private-429");
    assert_worker_failure(&private, "409 Conflict", "/refresh-model-list", true).await;
}

#[tokio::test]
async fn legacy_copilot_exchange_rejection_identifies_the_login() {
    for committed in [false, true] {
        assert_worker_failure(
            COPILOT_EXCHANGE,
            "409 Conflict",
            "/login copilot",
            committed,
        )
        .await;
    }
}

#[tokio::test]
async fn unselected_local_model_is_a_setup_error_not_a_transport_retry() {
    for (committed, status) in [(false, "400 Bad Request"), (true, "409 Conflict")] {
        assert_worker_failure(
            LOCAL_CHAT_MODEL_REQUIRED,
            status,
            "/refresh-model-list",
            committed,
        )
        .await;
    }
    for raw in [
        format!("quoted: {LOCAL_CHAT_MODEL_REQUIRED}"),
        format!("{LOCAL_CHAT_MODEL_REQUIRED} extra"),
        compatible(
            NVIDIA,
            "400 Bad Request",
            &serde_json::json!({"error": {"message":LOCAL_CHAT_MODEL_REQUIRED}}).to_string(),
        ),
    ] {
        assert!(worker_rejection::classify(&raw).is_none());
    }
}

#[tokio::test]
async fn legacy_multimodal_rejection_after_work_preserves_the_receipt() {
    assert_worker_failure(MULTIMODAL_DISABLED, "409 Conflict", "text-only", true).await;
    assert_worker_rejection(MULTIMODAL_DISABLED, "400 Bad Request", "text-only").await;
    let body = serde_json::json!({"error":{"message":MULTIMODAL_DISABLED,"id":"private-id"}});
    let wrapped = compatible(NVIDIA, "400 Bad Request", &body.to_string());
    assert_worker_failure(&wrapped, "409 Conflict", "text-only", true).await;
    let shown = client_error_body(&format!("{HOSTED_NO_REPLAY} {MULTIMODAL_DISABLED}"));
    assert_eq!(shown.matches(HOSTED_NO_REPLAY).count(), 1);
    assert!(shown.contains("text-only") && !shown.contains("--enable-multimodal"));
    let repeated = format!("{HOSTED_NO_REPLAY} {HOSTED_NO_REPLAY} {MULTIMODAL_DISABLED}");
    assert_eq!(client_error_body(&repeated), shown);
}

#[test]
fn legacy_worker_rejections_require_the_actual_code_or_complete_single_note() {
    let code = "model_not_available_for_integrator";
    for raw in [
        format!("provider response: {COPILOT_INTEGRATOR}"),
        format!("{COPILOT_INTEGRATOR} {{}}"),
        COPILOT_INTEGRATOR.replace("400 Bad Request", "503 Service Unavailable"),
        COPILOT_INTEGRATOR.replace("Copilot API", "Other API"),
        COPILOT_INTEGRATOR.replace("\"code\"", "\"message_code\""),
        COPILOT_INTEGRATOR
            .replace(code, "unrelated")
            .replace("vscode-chat", code),
        format!("provider response: {COPILOT_EXCHANGE}"),
        COPILOT_EXCHANGE.replace("401 Unauthorized", "503 Service Unavailable"),
        COPILOT_EXCHANGE.replace("Details: GitHub", "Details: OpenAI: expired; GitHub"),
        COPILOT_EXCHANGE.replace("{ Use", "{; Anthropic: not configured Use"),
        COPILOT_EXCHANGE.replace("Details: GitHub Copilot:", "Details: OpenAI:"),
        format!("provider response: {MULTIMODAL_DISABLED}"),
        format!("{MULTIMODAL_DISABLED} extra"),
    ] {
        assert!(worker_rejection::classify(&raw).is_none(), "{raw}");
        let (status, error) = execution_failure(anyhow::Error::msg(raw), false);
        assert_eq!(status, "502 Bad Gateway");
        let body = client_error_body(&format!("{error:#}"));
        assert!(
            !body.contains("/refresh-model-list")
                && !body.contains("/login copilot")
                && !body.contains("text-only"),
            "{body}"
        );
    }
    for (status, message) in [
        ("503 Service Unavailable", MULTIMODAL_DISABLED.to_owned()),
        ("400 Bad Request", format!("quoted: {MULTIMODAL_DISABLED}")),
        ("400 Bad Request", COPILOT_INTEGRATOR.to_owned()),
    ] {
        let body = serde_json::json!({"error":{"message":message,"code":code}});
        assert!(
            worker_rejection::classify(&compatible(NVIDIA, status, &body.to_string())).is_none()
        );
    }
}

#[test]
fn legacy_worker_rejections_do_not_supersede_unknown_or_cancelled_dispatch() {
    for committed in [false, true] {
        for stop in [TurnStop::Unknown, TurnStop::Cancelled] {
            for detail in [
                COPILOT_INTEGRATOR,
                COPILOT_EXCHANGE,
                MULTIMODAL_DISABLED,
                LOCAL_CHAT_MODEL_REQUIRED,
            ] {
                for raw in [
                    format!("{} {detail}", stop.marker()),
                    format!("{detail} {}", stop.marker()),
                ] {
                    assert_eq!(
                        Outcome::failure(&anyhow::Error::msg(raw.clone()))
                            == Outcome::UnknownOutcome,
                        stop == TurnStop::Unknown,
                    );
                    let (status, error) = execution_failure(anyhow::Error::msg(raw), committed);
                    assert_eq!(status, "502 Bad Gateway");
                    let shown = client_error_body(&format!("{error:#}"));
                    assert_eq!(turn_stop(&shown), Some(stop));
                    assert!(
                        !shown.contains("/model")
                            && !shown.contains("/login")
                            && !shown.contains("Copilot-Integration-Id")
                            && !shown.contains("--enable-multimodal"),
                        "{shown}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn bedrock_worker_and_cached_claude_logins_are_single_safe_conflicts() {
    for (failure, hint) in [
        (LEGACY_BEDROCK, "/login bedrock"),
        (
            "AWS credentials were not found. Set AWS_BEARER_TOKEN_BEDROCK, AWS_PROFILE, AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY, or run `aws sso login`.",
            "/login bedrock",
        ),
        (
            jcode_provider_core::transport::BEDROCK_CREDENTIALS_NOT_LOADED,
            "/login bedrock",
        ),
        (
            "No tokens/providers left: no usable provider right now. Anthropic/OpenAI usage may be exhausted and GitHub Copilot is not authenticated or currently unavailable. Details: Anthropic: Claude OAuth refresh token was previously rejected by Anthropic: private-detail",
            "/login claude",
        ),
    ] {
        assert_worker_rejection(failure, "409 Conflict", hint).await;
    }
}

#[tokio::test]
async fn first_claude_refresh_denial_is_a_login_conflict_not_an_outage() {
    let denied = "Claude token refresh failed (400 Bad Request): invalid_grant. Run `/login claude` to sign in again.";
    let expired = format!("Claude OAuth token is expired and refresh failed: {denied}");
    for failure in [
        denied.to_owned(),
        expired.clone(),
        format!("No tokens/providers left: no usable provider right now. Details: Anthropic: {expired}"),
        format!("OAuth refresh endpoint rejected the refresh token: {denied}"),
        format!("Claude token refresh fallback without scope failed: {denied}; scoped refresh error: Claude token refresh failed: invalid_scope"),
        "Claude OAuth token is expired and refresh failed: claude refresh token was previously rejected by the provider and cannot be refreshed. Run `/login claude` to sign in again.".into(),
        denied.replace("400 Bad Request", "401 Unauthorized").replace("invalid_grant", "refresh_token_reused"),
        denied.replace("400 Bad Request", "403 Forbidden").replace("invalid_grant", "refresh_token_invalidated"),
    ] {
        assert_worker_rejection(&failure, "409 Conflict", "/login claude").await;
        let (status, error) = execution_failure(anyhow::Error::msg(failure), false);
        let body = client_error_body(&format!("{error:#}"));
        assert_eq!(status, "409 Conflict", "{body}");
        assert!(body.contains("/login claude") && !body.contains("invalid_grant"));
    }
    for failure in [
        format!("quoted: {denied}"),
        format!("No tokens/providers left: Details: Anthropic: quoted {denied}"),
        denied.replace("invalid_grant", "quoted_invalid_grant"),
        denied.replace("400 Bad Request", "503 Service Unavailable"),
        "Claude OAuth token is expired and refresh failed: Claude token refresh failed: 503 Service Unavailable".into(),
    ] {
        assert_eq!(execution_failure(anyhow::Error::msg(failure), false).0, "502 Bad Gateway");
    }
    let (_, committed) = execution_failure(anyhow::Error::msg(expired.clone()), true);
    let body = client_error_body(&format!("{committed:#}"));
    assert_eq!(turn_stop(&body), Some(TurnStop::CommittedWork));
    assert!(body.contains("/login claude") && !body.contains("invalid_grant"));
    for stop in [TurnStop::Unknown, TurnStop::Cancelled] {
        let failure = format!("{expired} {}", stop.marker());
        let (status, error) = execution_failure(anyhow::Error::msg(failure), false);
        assert_eq!(status, "502 Bad Gateway");
        assert_eq!(
            turn_stop(&client_error_body(&format!("{error:#}"))),
            Some(stop)
        );
    }
}

#[test]
fn bedrock_worker_credentials_respect_terminal_boundaries_and_transport_types() {
    for committed in [false, true] {
        let (status, error) = execution_failure(anyhow::anyhow!(LEGACY_BEDROCK), committed);
        let body = client_error_body(&format!("{error:#}"));
        assert_eq!(status, "409 Conflict");
        assert_eq!(
            turn_stop(&body),
            committed.then_some(TurnStop::CommittedWork)
        );
        assert!(body.contains("/login bedrock") && !body.contains("private-"));
        assert!(!jcode_provider_core::classify_failover_error_message(&body).should_failover());
        for stop in [TurnStop::Unknown, TurnStop::Cancelled] {
            let raw = format!("{LEGACY_BEDROCK} {}", stop.marker());
            let (_, error) = execution_failure(anyhow::Error::msg(raw), committed);
            let body = client_error_body(&format!("{error:#}"));
            assert_eq!(turn_stop(&body), Some(stop));
            assert!(!body.contains("private-") && !body.contains("/login"));
        }
    }
    let network = LEGACY_BEDROCK.replace("Other(None)", "Io");
    let (status, error) = execution_failure(anyhow::Error::msg(network), false);
    assert_eq!(status, "502 Bad Gateway");
    let body = client_error_body(&format!("{error:#}"));
    assert!(!body.contains("/login") && !body.contains("private-"));
    assert!(worker_rejection::classify(&format!("quoted: {LEGACY_BEDROCK}")).is_none());
}

#[tokio::test]
async fn rejected_worker_input_reaches_the_client_and_ledger_once_without_network_advice() {
    for (endpoint, upstream, json, status, action) in [
        (
            NVIDIA,
            "422 Unprocessable Entity",
            r#"{"error":{"message":"input rejected by content safety screening"},"id":"private-trace"}"#,
            "400 Bad Request",
            "safety screening",
        ),
        (
            OPENROUTER,
            "402 Payment Required",
            r#"{"error":{"message":"Prompt tokens limit exceeded: 10213 > 9671. To increase, visit private-link", "code":402},"user_id":"private-user"}"#,
            "400 Bad Request",
            "10213",
        ),
        (
            OPENROUTER,
            "402 Payment Required",
            r#"{"error":{"code":402,"metadata":{"reason":"in_flight_budget_exhausted","limit_source":"openrouter_in_flight_budget","headers":{"Retry-After":"120"}}},"user_id":"private-user"}"#,
            "409 Conflict",
            "120 seconds",
        ),
    ] {
        assert_worker_rejection(&compatible(endpoint, upstream, json), status, action).await;
    }
}

async fn assert_worker_rejection(failure: &str, status: &str, action: &str) {
    assert_worker_failure(failure, status, action, false).await;
}

#[tokio::test]
async fn lost_worker_binding_is_a_conflict_even_after_a_tool_completed() {
    for failure in [
        "No active provider for this worker inference request",
        "no attached inference worker for session",
    ] {
        for committed in [false, true] {
            assert_worker_failure(failure, "409 Conflict", "Reconnect", committed).await;
            for stop in [TurnStop::Unknown, TurnStop::Cancelled] {
                let raw = format!("{} {failure}", stop.marker());
                let (status, error) = execution_failure(anyhow::Error::msg(raw), committed);
                assert_eq!(status, "502 Bad Gateway");
                let body = client_error_body(&format!("{error:#}"));
                assert_eq!(turn_stop(&body), Some(stop));
                assert!(!body.contains("Reconnect"));
            }
            let quoted = anyhow::Error::msg(failure).context("provider response");
            assert_eq!(execution_failure(quoted, committed).0, "502 Bad Gateway");
        }
    }
}

async fn assert_worker_failure(failure: &str, status: &str, action: &str, committed: bool) {
    for stream in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let ctx = context(root.path());
        let storage = ctx.store().root().to_path_buf();
        let failure = failure.to_owned();
        let calls = Arc::new(AtomicUsize::new(0));
        let n = calls.clone();
        let executor: TurnExecutor = Arc::new(move |_, _, _| {
            n.fetch_add(1, Ordering::SeqCst);
            let failure = failure.clone();
            Box::pin(async move {
                if committed {
                    live_event_reporter().unwrap()(LiveTurnEvent::ToolDone {
                        id: "write".into(),
                        output: "applied".into(),
                        is_error: false,
                    });
                }
                anyhow::bail!(failure)
            })
        });
        let (wire, metrics) = admitted_turn(
            ctx,
            Some(executor),
            stream,
            None,
            br#"{"prompt":"hello","provider":"worker"}"#,
        )
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(scan_inflight_checkpoints(root.path()).is_empty());
        let ledger = turn_log::read(&storage, "test-tenant", "session");
        assert_eq!(ledger.len(), 1);
        assert_eq!(ledger[0].status, status);
        let metrics = metrics.lock().unwrap();
        assert_eq!(metrics.recent_turns[0].status, status);
        assert_eq!(metrics.active_turns, 0);
        let usage = metrics.session_usage.snapshot(true);
        let summary = &usage[0].last_error.as_ref().unwrap().message;
        assert!(wire.contains(status), "{wire}");
        for text in [&wire, ledger[0].error.as_ref().unwrap(), summary] {
            assert!(text.contains(action), "{text}");
            assert_eq!(
                text.matches(HOSTED_NO_REPLAY).count(),
                usize::from(committed)
            );
            if committed {
                assert!(text.contains("Check the conversation and workspace"));
                assert_eq!(turn_stop(text), Some(TurnStop::CommittedWork));
                assert!(
                    !jcode_provider_core::classify_failover_error_message(text).should_failover()
                );
            }
            assert!(
                !text.contains("private-")
                    && !text.contains("DNS")
                    && !text.contains("DispatchFailure"),
                "{text}"
            );
            assert!(!text.contains("429") && !text.contains("502"), "{text}");
            if matches!(
                action,
                "/refresh-model-list"
                    | "/login copilot"
                    | "text-only"
                    | "ollama list"
                    | "tool calls"
                    | "base URL"
            ) {
                assert!(text.contains("/model"), "{text}");
                assert_eq!(
                    text.contains("Check the conversation and workspace"),
                    committed
                );
                assert!(
                    !jcode_provider_core::classify_failover_error_message(text).should_failover()
                );
                assert!(!jcode_provider_core::transport::is_transient_provider_error(text));
                for raw in [
                    "Copilot-Integration-Id",
                    "model_not_available",
                    "--enable-multimodal",
                    "401 Unauthorized",
                    "No tokens/providers",
                    "/usage",
                    "qwen3",
                    "llama3",
                    "phi4-mini",
                    "localhost",
                    "registry.ollama.ai",
                ] {
                    assert!(!text.contains(raw), "{text}");
                }
            }
            if action == "safety screening" {
                assert!(!text.contains("/model"));
                assert!(
                    !jcode_provider_core::classify_failover_error_message(text).should_failover()
                );
            }
        }
    }
}

#[test]
fn provider_rejections_do_not_lose_the_committed_work_boundary() {
    for (endpoint, upstream, json, hint) in [
        (
            OPENROUTER,
            "402 Payment Required",
            r#"{"error":{"code":402,"metadata":{"reason":"weight_exceeds_budget","limit_source":"openrouter_credits"}},"user_id":"private-user"}"#,
            "JCODE_OPENROUTER_MAX_TOKENS",
        ),
        (
            NVIDIA,
            "400 Bad Request",
            r#"{"detail":"Function id 'private-id': DEGRADED function cannot be invoked"}"#,
            "temporarily unavailable",
        ),
        (
            "https://api.groq.com/openai/v1/chat/completions",
            "401 Unauthorized",
            r#"{"error":{"code":"invalid_api_key","message":"Invalid API Key"}}"#,
            "/login key",
        ),
        (
            "https://example.invalid/v1/chat/completions",
            "413 Payload Too Large",
            r#"{"error":{"message":"Request too large for model, rate limit 429"}}"#,
            "shorter",
        ),
        (
            NVIDIA,
            "400 Bad Request",
            r#"{"error":{"message":"The provided messages contain images, but private-model does not support image input"}}"#,
            "image-capable",
        ),
        (
            NVIDIA,
            "404 Not Found",
            r#"{"error":{"type":"not_found_error","message":"model 'private-model' not found"}}"#,
            "/refresh-model-list",
        ),
        (
            NVIDIA,
            "401 Unauthorized",
            r#"{"error":{"type":"authentication_error","message":"Authentication Fails, Your api key: private-key"}}"#,
            "/login key",
        ),
        (
            NVIDIA,
            "402 Payment Required",
            r#"{"error":{"type":"insufficient_balance_error","message":"Insufficient Balance (request_id: private-id)"}}"#,
            "provider balance",
        ),
    ] {
        for committed in [false, true] {
            let error = anyhow::Error::msg(compatible(endpoint, upstream, json));
            let (status, error) = execution_failure(error, committed);
            assert!(
                !matches!(status, "502 Bad Gateway" | "429 Too Many Requests"),
                "{error:#}"
            );
            let body = client_error_body(&format!("{error:#}"));
            assert!(body.contains(hint), "{body}");
            assert!(!body.contains("private-") && !body.contains("DNS"));
            assert_eq!(
                turn_stop(&body),
                committed.then_some(TurnStop::CommittedWork)
            );
            if committed {
                assert!(body.contains(HOSTED_NO_REPLAY));
            }
        }
    }
}

#[test]
fn account_and_endpoint_rejections_have_distinct_private_recovery_guidance() {
    use jcode_provider_core::models::ChatGptModelUnavailable;
    let endpoint = compatible(
        "https://example.invalid/private-token/v1/chat/completions",
        "404 Not Found",
        r#"{"error":{"message":"private user 429 invalid_api_key, please retry"}}"#,
    );
    for committed in [false, true] {
        for (error, hint) in [
            (
                anyhow::Error::new(ChatGptModelUnavailable),
                "ChatGPT account",
            ),
            (anyhow::Error::msg(endpoint.clone()), "base URL"),
        ] {
            let (status, error) = execution_failure(error, committed);
            let body = client_error_body(&format!("{error:#}"));
            if !committed {
                assert_eq!(status, "400 Bad Request");
            }
            assert_eq!(
                turn_stop(&body),
                committed.then_some(TurnStop::CommittedWork)
            );
            assert_eq!(body.contains("workspace"), committed, "{body}");
            assert!(
                body.contains(hint)
                    && body.contains("/refresh-model-list")
                    && body.contains("/model"),
                "{body}"
            );
            assert_eq!(body.contains("HTTP 404"), hint == "base URL");
            for private in [
                "invalid_api_key",
                "private",
                "example.invalid",
                "retry",
                "resend",
                "429",
            ] {
                assert!(!body.contains(private), "{body}");
            }
            assert!(!jcode_provider_core::classify_failover_error_message(&body).should_failover());
        }
    }
    let bad_input = compatible(
        NVIDIA,
        "400 Bad Request",
        r#"{"error":{"message":"404 Not Found"}}"#,
    );
    let shown = client_error_body(&bad_input);
    assert!(!shown.contains("base URL") && !shown.contains("404"));
    let quoted = format!("quoted: {ChatGptModelUnavailable}");
    assert!(!client_error_body(&quoted).contains("/refresh-model-list"));
}

#[test]
fn local_model_not_loaded_never_dumps_the_server_inventory() {
    let inventory = "private-checkpoint, ".repeat(80);
    let json = serde_json::json!({"error": {
        "message":format!("Model 'private-model' not found: no model is currently loaded, and 6 models are available ({inventory})")
    }});
    let raw = compatible(
        "http://127.0.0.1:1234/v1/chat/completions",
        "404 Not Found",
        &json.to_string(),
    )
    .replace("\nHint:", "\nLocal endpoint hint:");
    let (status, error) = execution_failure(anyhow::Error::msg(raw), false);
    let body = client_error_body(&format!("{error:#}"));
    assert_eq!(status, "400 Bad Request");
    assert!(
        body.contains("Load a model") && body.contains("/refresh-model-list"),
        "{body}"
    );
    assert!(!body.contains("private-") && !body.contains("127.0.0.1"));
}

const OLLAMA: &str = "http://localhost:11434/v1/chat/completions";

fn ollama_failure(model: &str, status: &str, kind: &str, message: &str) -> String {
    // Ollama's middleware/openai.go uses json.Encoder.Encode (trailing LF).
    // Released workers preserve that LF and add their own line before the hint.
    let body = serde_json::json!({"error": {
        "message": message, "type": kind, "param": null, "code": null
    }});
    compatible(OLLAMA, status, &format!("{body}\n"))
        .replace("model: private-model", &format!("model: {model}"))
        .replace("\nHint:", "\nOllama hint:")
}

#[tokio::test]
async fn ollama_chat_rejections_preserve_receipts_without_exposing_model_or_retrying() {
    for (failure, action) in [
        (
            ollama_failure(
                "qwen3:8b",
                "404 Not Found",
                "not_found_error",
                "model 'qwen3:8b' not found",
            ),
            "ollama list",
        ),
        (
            ollama_failure(
                "llama3.2",
                "404 Not Found",
                "not_found_error",
                r#"model "llama3.2" not found, try pulling it first"#,
            ),
            "ollama list",
        ),
        (
            ollama_failure(
                "phi4-mini:latest",
                "400 Bad Request",
                "invalid_request_error",
                "registry.ollama.ai/library/phi4-mini:latest does not support tools",
            ),
            "tool calls",
        ),
        (
            compatible(
                NVIDIA,
                "404 Not Found",
                "{\"error\":{\"code\":\"model_not_found\"}}\r\n \t",
            ),
            "/refresh-model-list",
        ),
    ] {
        for committed in [false, true] {
            let status = if committed {
                "409 Conflict"
            } else {
                "400 Bad Request"
            };
            assert_worker_failure(&failure, status, action, committed).await;
        }
    }
}

#[test]
fn compatible_rejections_require_one_response_and_never_trust_quoted_hints() {
    let missing = ollama_failure(
        "qwen3:8b",
        "404 Not Found",
        "not_found_error",
        "model 'qwen3:8b' not found",
    );
    let tools = ollama_failure(
        "phi4-mini:latest",
        "400 Bad Request",
        "invalid_request_error",
        "registry.ollama.ai/library/phi4-mini:latest does not support tools",
    )
    .replace("Ollama hint:", "Hint:");
    let latest = tools.replace("model: phi4-mini:latest", "model: phi4-mini");
    assert!(
        worker_rejection::classify(&latest)
            .unwrap()
            .1
            .contains("tool calls")
    );
    for raw in [
        missing.replace("\n\nOllama hint:", "\n{}\nOllama hint:"),
        missing.replace("\n\nOllama hint:", "Ollama hint:"),
        missing.replace("\n\nOllama hint:", "\n\nOther hint:"),
        format!("{missing}\n{{}}"),
        missing.replace("404 Not Found", "503 Service Unavailable"),
        missing.replace("model: qwen3:8b", "model: qwen3:4b"),
        missing.replace("not_found_error", "invalid_request_error"),
        tools.replace("invalid_request_error", "other"),
        tools.replace("400 Bad Request", "401 Unauthorized"),
        tools.replace("registry.ollama.ai", "quoted: registry.ollama.ai"),
        tools.replace("model: phi4-mini:latest", "model: other"),
        tools.replace("does not support tools", "does not support tools: quoted"),
    ] {
        assert!(worker_rejection::classify(&raw).is_none(), "{raw}");
    }
    for endpoint in [
        "https://localhost:11434@private-site.invalid/v1/chat/completions",
        "https://private-site.invalid/v1/chat/completions?next=http://localhost:11434",
        "https://localhost.private-site.invalid:11434/v1/chat/completions",
    ] {
        let (_, error) =
            execution_failure(anyhow::Error::msg(missing.replace(OLLAMA, endpoint)), false);
        let shown = client_error_body(&format!("{error:#}"));
        assert!(shown.contains("/refresh-model-list"), "{shown}");
        assert!(
            !shown.to_lowercase().contains("ollama") && !shown.contains("private-"),
            "{shown}"
        );
    }
}

#[tokio::test]
async fn compatible_untyped_404_checks_the_base_url_and_model_not_request_parameters() {
    let raw = compatible(
        "https://private-host.invalid/?token=private-url",
        "404 Not Found",
        "404 page not found\nprivate-429",
    );
    assert_worker_rejection(&raw, "400 Bad Request", "base URL").await;
    for wrapped in [
        format!("provider: {raw}"),
        raw.replace("  auth:", "  invalid:"),
    ] {
        let shown = client_error_body(&wrapped);
        assert!(
            !shown.contains("private-") && !shown.contains("429"),
            "{shown}"
        );
    }
    for stop in [TurnStop::Unknown, TurnStop::Cancelled] {
        for failure in [
            format!("{} worker failed after dispatch: {raw}", stop.marker()),
            format!("{raw} {}", stop.marker()),
        ] {
            let (_, error) = execution_failure(anyhow::Error::msg(failure), true);
            let shown = client_error_body(&format!("{error:#}"));
            assert_eq!(turn_stop(&shown), Some(stop));
            assert!(
                !shown.contains("private-") && !shown.contains("/model"),
                "{shown}"
            );
        }
    }
}

#[test]
fn api_key_and_refresh_failures_are_not_tenant_auth_or_usage_errors() {
    for (detail, hint) in [
        (
            r#"OpenAI API error 401 Unauthorized: {"error":{"message":"private-key","code":"invalid_api_key"}}"#,
            "/login key",
        ),
        (
            r#"Gemini streamGenerateContent failed: Gemini request streamGenerateContent failed (HTTP 400 Bad Request): {"error":{"details":[{"reason":"API_KEY_INVALID","metadata":{"project":"private-project"}}]}}"#,
            "/login key",
        ),
        (
            r#"Gemini Code Assist setup failed during loadCodeAssist: Gemini token refresh failed: {"error":"invalid_grant","error_description":"private-detail"}"#,
            "/login",
        ),
        (
            "Claude OAuth refresh token was previously rejected by Anthropic: private-detail",
            "/login claude",
        ),
        (
            "auth proxy OAuth renewal unavailable: 401 Unauthorized private-key",
            "/login",
        ),
        (
            "no active provider for this worker inference request",
            "Reconnect",
        ),
    ] {
        let (status, error) = execution_failure(anyhow::Error::msg(detail), false);
        let body = client_error_body(&format!("{error:#}"));
        assert_eq!(status, "409 Conflict", "{body}");
        assert!(body.contains(hint) && !body.contains("private-"), "{body}");
        assert!(!body.contains(VaultRouteError::Missing.message()));
    }
}

#[test]
fn explicit_stop_beats_escaped_rejection_and_any_billing_hint() {
    for committed in [false, true] {
        for (marker, expected) in [
            (r"tool outcome unknown\u003a", TurnStop::Unknown),
            (
                r"hosted turn explicitly cancel\u006ced",
                TurnStop::Cancelled,
            ),
            (r"hosted turn not replayable\u003a", TurnStop::CommittedWork),
        ] {
            let body = format!(
                r#"{{"error":{{"code":402,"message":"Prompt tokens limit exceeded: 9200 > 8317. private-text","cause":"{marker} 429"}}}}"#
            );
            for raw in [
                compatible(OPENROUTER, "402 Payment Required", &body),
                COPILOT_INTEGRATOR.replace("vscode-chat", &format!("private-id {marker} 429")),
            ] {
                assert_eq!(
                    Outcome::failure(&anyhow::Error::msg(raw.clone())) == Outcome::UnknownOutcome,
                    expected == TurnStop::Unknown,
                );
                let (status, err) = execution_failure(anyhow::Error::msg(raw), committed);
                let shown = client_error_body(&format!("{err:#}"));
                assert_eq!(turn_stop(&shown), Some(expected), "{shown}");
                assert!(
                    !shown.contains("private-")
                        && !shown.contains("9200")
                        && !shown.contains("/model")
                );
                assert!(!status.starts_with("429"));
            }
        }
    }
}

#[test]
fn transport_status_and_envelope_are_authoritative_not_quoted_errors() {
    let quote = r#"{"error":{"code":402,"message":"Prompt tokens limit exceeded: 10213 > 9671. private-text"}}"#;
    let valid = compatible(OPENROUTER, "402 Payment Required", quote);
    for raw in [
        format!("transport: {valid}"),
        compatible(NVIDIA, "402 Payment Required", quote),
        compatible(OPENROUTER, "429 Too Many Requests", quote),
        compatible(OPENROUTER, "402 Payment Required", &format!("{quote} {{}}")),
        valid.replace("9671.", "9671.2"),
        valid.replace("10213", "12"),
        valid.replace("10213", "21474836480"),
        valid.replace("402 Payment Required", "400 Bad Request"),
        valid.replace("\"code\":402", "\"code\":500"),
        valid.replace("\"message\"", "\"quoted_message\""),
    ] {
        assert!(worker_rejection::classify(&raw).is_none(), "{raw}");
    }
    let rate = compatible(OPENROUTER, "429 Too Many Requests", quote);
    let (status, _) = execution_failure(anyhow::Error::msg(rate), false);
    assert_eq!(status, "429 Too Many Requests");
    let quoted = compatible(
        OPENROUTER,
        "400 Bad Request",
        r#"{"error":{"message":"quoted 429 Too Many Requests"}}"#,
    );
    let (status, error) = execution_failure(anyhow::Error::msg(quoted), false);
    assert_eq!(status, "400 Bad Request");
    assert!(!client_error_body(&error.to_string()).contains("429"));
}

#[test]
fn token_counts_and_wait_hints_are_not_failover_status_codes() {
    for n in [401, 402, 403, 413, 429, 4291, 9671] {
        for payload in [
            serde_json::json!({"error":{"code":402, "message":format!("Prompt tokens limit exceeded: 10213 > {n}. Check credits")}}),
            serde_json::json!({"error":{"code":402, "metadata":{
                "reason":"in_flight_budget_exhausted", "limit_source":"openrouter_in_flight_budget",
                "headers":{"Retry-After":n.to_string()}
            }}}),
        ] {
            let raw = compatible(OPENROUTER, "402 Payment Required", &payload.to_string());
            let (status, error) = execution_failure(anyhow::Error::msg(raw), false);
            let body = client_error_body(&error.to_string());
            let reply = format!("turn failed ({status}): {body}");
            assert!(
                !jcode_provider_core::classify_failover_error_message(&reply).should_failover(),
                "{reply}"
            );
            if n > 1000 {
                assert!(body.contains(&n.to_string()), "{body}");
            }
        }
    }
}

#[test]
fn lost_worker_is_not_a_retryable_transport_failure_or_a_login_failure() {
    use jcode_provider_core::recovery::HOSTED_UNKNOWN;
    for committed in [false, true] {
        let lost = format!(
            "{HOSTED_UNKNOWN} inference worker disconnected or silent: execution worker disconnected"
        );
        let (_, error) = execution_failure(anyhow::Error::msg(lost), committed);
        let body = client_error_body(&format!("{error:#}"));
        assert_eq!(turn_stop(&body), Some(TurnStop::Unknown));
        assert_eq!(body.matches(HOSTED_UNKNOWN).count(), 1);
        assert!(
            body.contains("may have run") && !body.contains("/login"),
            "{body}"
        );
    }
}

#[tokio::test]
async fn silent_worker_keeps_the_unknown_marker_and_recovery_advice() {
    use anyhow::Context;
    use jcode_provider_core::recovery::HOSTED_UNKNOWN;
    for (committed, wrapped) in [(false, false), (true, false), (false, true), (true, true)] {
        // Keep the Tokio source, just as Request::recv and infer do.
        let lost = tokio::time::timeout(std::time::Duration::ZERO, std::future::pending::<()>())
            .await
            .context("worker reply deadline expired")
            .context("hosted turn outcome unknown: inference worker disconnected or silent")
            .unwrap_err();
        let lost = if wrapped {
            lost.context("hosted turn outcome unknown: worker failed after dispatch")
        } else {
            lost
        };
        let (_, error) = execution_failure(lost, committed);
        let body = client_error_body(&format!("{error:#}"));
        assert_eq!(turn_stop(&body), Some(TurnStop::Unknown));
        assert_eq!(body.matches(HOSTED_UNKNOWN).count(), 1);
        assert!(
            body.contains("may have run") && body.contains("Reconnect"),
            "{body}"
        );
        assert!(body.contains("reply deadline expired"));
        assert!(!body.contains("deadline has elapsed"));
    }
}

#[tokio::test]
async fn committed_worker_loss_retains_one_unknown_boundary_and_specific_advice() {
    use anyhow::Context;
    use jcode_provider_core::recovery::{HOSTED_UNKNOWN, INFERENCE_NO_REPLAY};
    for committed in [false, true] {
        for deadline in [false, true] {
            let lost = if deadline {
                tokio::time::timeout(std::time::Duration::ZERO, std::future::pending::<()>())
                    .await
                    .context("worker reply deadline expired")
                    .unwrap_err()
            } else {
                anyhow::anyhow!("execution worker disconnected")
            };
            // The reverse RPC, checked stream and agent each preserve their
            // own boundary. A later inference can also have prior tool work.
            let lost = lost
                .context("hosted turn outcome unknown: inference worker disconnected or silent")
                .context("hosted turn outcome unknown: worker failed after dispatch")
                .context(INFERENCE_NO_REPLAY);
            let (status, error) = execution_failure(lost, committed);
            let body = client_error_body(&format!("{error:#}"));
            assert_eq!(status, "502 Bad Gateway");
            assert_eq!(turn_stop(&body), Some(TurnStop::Unknown));
            assert_eq!(body.matches(HOSTED_UNKNOWN).count(), 1, "{body}");
            assert_eq!(body.contains("reply deadline expired"), deadline, "{body}");
            assert_eq!(
                body.contains("connection to the device"),
                !deadline,
                "{body}"
            );
            assert!(body.contains("workspace") && body.contains("may have run"));
            for raw in [
                "worker failed after dispatch",
                INFERENCE_NO_REPLAY,
                "deadline has elapsed",
                "/login",
            ] {
                assert!(!body.contains(raw), "{body}");
            }
            assert!(!jcode_provider_core::classify_failover_error_message(&body).should_failover());
        }
    }
}

#[test]
fn unverified_worker_error_is_not_a_confirmed_disconnect_or_a_replay_hint() {
    use jcode_provider_core::recovery::{HOSTED_UNKNOWN, INFERENCE_NO_REPLAY};
    let loss = "inference worker disconnected or silent: execution worker disconnected";
    for inner in [
        format!("provider quoted {HOSTED_UNKNOWN} {loss}"),
        format!("{HOSTED_UNKNOWN} {loss} with extra details"),
        "private-provider-detail 429 retry now".to_owned(),
    ] {
        let err = anyhow::Error::msg(inner)
            .context("hosted turn outcome unknown: worker failed after dispatch")
            .context(INFERENCE_NO_REPLAY);
        let (status, error) = execution_failure(err, true);
        let body = client_error_body(&format!("{error:#}"));
        assert_eq!(status, "502 Bad Gateway");
        assert_eq!(turn_stop(&body), Some(TurnStop::Unknown));
        assert_eq!(body.matches(HOSTED_UNKNOWN).count(), 1, "{body}");
        assert!(
            body.contains("model worker") && body.contains("workspace"),
            "{body}"
        );
        for text in [
            "private-provider-detail",
            "retry now",
            "connection to the device",
            "reply deadline",
            "429",
        ] {
            assert!(!body.contains(text), "{body}");
        }
        assert!(!jcode_provider_core::classify_failover_error_message(&body).should_failover());
    }
}

#[test]
fn transport_errors_and_unrecognized_worker_failures_do_not_expose_keys() {
    for detail in [
        "upstream: Authorization: Bearer private-secret failed",
        "Failed to send OpenAI-compatible chat request\n  endpoint: http://127.0.0.1:8080/v1/chat/completions?key=private-url\n  model: private-model\n  auth: private-auth\nLocal endpoint hint: private-hint",
        &compatible(
            NVIDIA,
            "429 Too Many Requests",
            r#"{"error":{"message":"private-user"}}"#,
        ),
    ] {
        let body = client_error_body(detail);
        assert!(!body.contains("private-"), "{body}");
    }
}
