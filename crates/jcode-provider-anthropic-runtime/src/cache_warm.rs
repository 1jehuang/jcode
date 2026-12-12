//! Zero-output (`max_tokens: 0, stream: false`) Anthropic prompt-cache warming.
//!
//! Reproduces the exact wire request prefix (model, system blocks, tools, messages,
//! adaptive thinking / output_config, metadata, service_tier, beta headers) so the
//! refresh lands on the identical server-side cache key and extends its TTL without
//! generating any assistant tokens.

use super::*;
use crate::sse_types::UsageInfo;
use jcode_provider_core::{PromptCacheWarmOutcome, PromptCacheWarmUsage};
use serde::Deserialize;

const WARM_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

#[derive(Deserialize)]
struct WarmResponseBody {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    usage: Option<UsageInfo>,
}

/// Reasons a built `ApiRequest` cannot be sent as a `max_tokens: 0` pre-warm.
fn prewarm_rejection(request: &ApiRequest) -> Option<&'static str> {
    if matches!(request.thinking, Some(ApiThinking::Enabled { .. })) {
        return Some("budget-based thinking is incompatible with max_tokens=0");
    }
    if request.messages.is_empty() {
        return Some("conversation has no messages to warm");
    }
    None
}

impl AnthropicProvider {
    pub(super) async fn warm_prompt_cache_split(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system_static: &str,
        system_dynamic: &str,
    ) -> PromptCacheWarmOutcome {
        if self.tenant.is_some() {
            return PromptCacheWarmOutcome::Unsupported("tenant proxy does not support prewarm");
        }

        let (mut token, is_oauth) = match self.get_access_token().await {
            Ok(resolved) => resolved,
            Err(err) => {
                return PromptCacheWarmOutcome::FatalError {
                    status: None,
                    message: format!(
                        "Failed to resolve Anthropic credentials for cache warm: {err:#}"
                    ),
                };
            }
        };

        if !is_oauth && !self.first_party_api() {
            return PromptCacheWarmOutcome::Unsupported(
                "custom Anthropic API gateway is not validated for max_tokens=0 prewarm",
            );
        }

        if is_oauth
            && self.tenant.is_none()
            && let Err(err) = ensure_oauth_preflight(
                &self.client,
                &token,
                &self.oauth_session_id,
                &self.oauth_preflight_done,
            )
            .await
        {
            jcode_base::logging::debug(&format!(
                "Anthropic cache warm OAuth preflight warning: {err:#}"
            ));
        }

        let model = self
            .model
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let api_model = strip_1m_suffix(&model).to_string();

        let server_tools = self.server_tools_for_request(is_oauth || self.first_party_api(), tools);
        let tools = native_web_search::without_local_websearch(tools, &server_tools);
        let api_tools = self.format_tools(&tools, is_oauth);
        let api_messages =
            self.format_messages_native(messages, is_oauth, &api_tools, !server_tools.is_empty());
        let (thinking, output_config, temperature) =
            self.build_reasoning_request_parts(&model, is_oauth);

        let request = ApiRequest {
            model: api_model,
            max_tokens: 0,
            system: build_system_param_split(system_static, system_dynamic, is_oauth),
            messages: format_messages_with_identity(api_messages, is_oauth),
            tools: jcode_provider_anthropic::request_tools(api_tools, server_tools),
            metadata: if is_oauth {
                Some(self.request_metadata())
            } else {
                None
            },
            thinking,
            output_config,
            temperature,
            service_tier: self.current_service_tier_for_model(&model),
            stream: false,
        };

        if let Some(reason) = prewarm_rejection(&request) {
            return PromptCacheWarmOutcome::Unsupported(reason);
        }

        let mut attempted_refresh = false;
        loop {
            match self
                .send_warm_once(&token, is_oauth, &model, &request)
                .await
            {
                WarmAttempt::Done(outcome) => return outcome,
                WarmAttempt::Unauthorized => {
                    if !is_oauth || attempted_refresh {
                        return PromptCacheWarmOutcome::FatalError {
                            status: Some(401),
                            message: "Anthropic cache warm returned HTTP 401 Unauthorized"
                                .to_string(),
                        };
                    }
                    attempted_refresh = true;
                    match force_refresh_oauth_token(
                        Arc::clone(&self.credentials),
                        &self.oauth_refresh_label(),
                    )
                    .await
                    {
                        Ok(refreshed) => {
                            token = refreshed;
                            continue;
                        }
                        Err(err) => {
                            return PromptCacheWarmOutcome::FatalError {
                                status: Some(401),
                                message: format!(
                                    "Anthropic cache warm OAuth refresh failed: {err:#}"
                                ),
                            };
                        }
                    }
                }
            }
        }
    }

    async fn send_warm_once(
        &self,
        token: &str,
        is_oauth: bool,
        model_name: &str,
        request: &ApiRequest,
    ) -> WarmAttempt {
        let url = if is_oauth {
            self.direct_transport
                .oauth_api_url
                .as_deref()
                .unwrap_or(API_URL_OAUTH)
        } else {
            self.direct_transport.api_url.as_str()
        };

        let mut req = self.client.post(url);
        if !is_oauth {
            match self.direct_transport.headers.clone() {
                Ok(headers) => req = req.headers(headers),
                Err(err) => {
                    return WarmAttempt::Done(PromptCacheWarmOutcome::FatalError {
                        status: None,
                        message: err,
                    });
                }
            }
        }
        req = req
            .header("anthropic-version", API_VERSION)
            .header("accept", "application/json");

        if is_oauth {
            let beta_header = anthropic_beta_header_with_thinking(
                oauth_beta_headers(model_name),
                request.thinking.is_some(),
            );
            let beta_header = reasoning_request::with_binding_beta(&beta_header, &request.thinking);
            req = apply_oauth_attribution_headers(
                req.header("Authorization", format!("Bearer {}", token))
                    .header("User-Agent", CLAUDE_CLI_USER_AGENT)
                    .header("anthropic-beta", beta_header),
                &self.oauth_session_id,
            );
        } else {
            let beta_header = if is_1m_model(model_name) {
                "prompt-caching-2024-07-31,context-1m-2025-08-07"
            } else {
                "prompt-caching-2024-07-31"
            };
            let beta_header =
                anthropic_beta_header_with_thinking(beta_header, request.thinking.is_some());
            let beta_header = reasoning_request::with_binding_beta(&beta_header, &request.thinking);
            req = match self.direct_transport.auth_mode.as_str() {
                "none" => req,
                "bearer" => req.header("Authorization", format!("Bearer {token}")),
                "header" => {
                    let header = match HeaderName::from_bytes(
                        self.direct_transport.auth_header.trim().as_bytes(),
                    ) {
                        Ok(name) => name,
                        Err(err) => {
                            return WarmAttempt::Done(PromptCacheWarmOutcome::FatalError {
                                status: None,
                                message: format!("invalid JCODE_ANTHROPIC_AUTH_HEADER: {err}"),
                            });
                        }
                    };
                    req.header(header, token)
                }
                value => {
                    return WarmAttempt::Done(PromptCacheWarmOutcome::FatalError {
                        status: None,
                        message: format!("invalid JCODE_ANTHROPIC_AUTH value '{value}'"),
                    });
                }
            };
            req = req.header("anthropic-beta", beta_header);
        }

        let compression_mode = jcode_base::provider::request_compression_mode();
        let req = match jcode_provider_core::request_compression::json_body(
            req,
            url,
            request,
            compression_mode,
        ) {
            Ok(req) => req,
            Err(err) => {
                return WarmAttempt::Done(PromptCacheWarmOutcome::FatalError {
                    status: None,
                    message: format!("Failed to encode cache warm body: {err:#}"),
                });
            }
        };

        let response = match jcode_provider_core::transport::send_with_initial_response_timeout(
            req,
            WARM_REQUEST_TIMEOUT,
        )
        .await
        {
            Ok(resp) => resp,
            Err(err) => {
                return WarmAttempt::Done(PromptCacheWarmOutcome::RetryableError {
                    status: None,
                    message: format!("Anthropic cache warm network error: {err:#}"),
                });
            }
        };

        let status = response.status();
        let usage_label = usage_recording::credential_label(is_oauth, token);

        if is_oauth && (status.is_success() || status.as_u16() == 429) {
            let headers = response.headers().clone();
            let label = usage_label.clone();
            let quota_token = token.to_string();
            tokio::task::spawn_blocking(move || {
                jcode_base::usage::record_anthropic_response_limits(
                    &quota_token,
                    label.as_deref(),
                    &headers,
                );
            });
        }

        if status.as_u16() == 401 {
            return WarmAttempt::Unauthorized;
        }

        if !status.is_success() {
            let code = status.as_u16();
            let body = jcode_base::util::http_error_body(response, "HTTP error").await;
            let message = format!("Anthropic cache warm HTTP {code}: {body}");
            if code == 408 || code == 429 || code >= 500 {
                return WarmAttempt::Done(PromptCacheWarmOutcome::RetryableError {
                    status: Some(code),
                    message,
                });
            }
            return WarmAttempt::Done(PromptCacheWarmOutcome::FatalError {
                status: Some(code),
                message,
            });
        }

        let body: WarmResponseBody = match response.json().await {
            Ok(parsed) => parsed,
            Err(err) => {
                return WarmAttempt::Done(PromptCacheWarmOutcome::RetryableError {
                    status: Some(status.as_u16()),
                    message: format!("Failed to parse Anthropic cache warm JSON response: {err}"),
                });
            }
        };

        let Some(usage) = body.usage else {
            return WarmAttempt::Done(PromptCacheWarmOutcome::FatalError {
                status: Some(status.as_u16()),
                message: "Anthropic cache warm response missing usage object".to_string(),
            });
        };

        let served_model = body.model.unwrap_or_else(|| model_name.to_string());
        let input_tokens = usage.input_tokens.map(u64::from).unwrap_or(0);
        let output_tokens = usage.output_tokens.map(u64::from).unwrap_or(0);
        let cache_read_input_tokens = usage.cache_read_input_tokens.map(u64::from).unwrap_or(0);
        let cache_creation_input_tokens = usage
            .cache_creation_input_tokens
            .map(u64::from)
            .unwrap_or(0);
        let cache_creation_5m_tokens = usage
            .cache_creation
            .as_ref()
            .and_then(|c| c.ephemeral_5m_input_tokens);
        let cache_creation_1h_tokens = usage
            .cache_creation
            .as_ref()
            .and_then(|c| c.ephemeral_1h_input_tokens);
        let service_tier = usage.service_tier;

        if let Some(label) = usage_label.clone() {
            let model_for_record = served_model.clone();
            let tier_for_record = service_tier.clone();
            if let Err(err) = tokio::task::spawn_blocking(move || {
                jcode_base::provider_activity::record_anthropic_oauth_usage(
                    &label,
                    &model_for_record,
                    Some(input_tokens),
                    Some(output_tokens),
                    Some(cache_read_input_tokens),
                    Some(cache_creation_input_tokens),
                    tier_for_record.as_deref(),
                    cache_creation_5m_tokens,
                    cache_creation_1h_tokens,
                );
            })
            .await
            {
                jcode_base::logging::debug(&format!(
                    "Anthropic cache warm usage recording task failed: {err}"
                ));
            }
        }

        WarmAttempt::Done(PromptCacheWarmOutcome::Warmed(PromptCacheWarmUsage {
            model: served_model,
            input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
            cache_creation_5m_tokens,
            cache_creation_1h_tokens,
            service_tier,
            account_label: usage_label,
        }))
    }
}

enum WarmAttempt {
    Done(PromptCacheWarmOutcome),
    Unauthorized,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn budget_thinking_is_rejected_while_adaptive_is_allowed() {
        let base_msg = ApiMessage {
            role: "user".into(),
            content: vec![ApiContentBlock::Text {
                text: "hello".into(),
                cache_control: None,
            }],
        };
        let adaptive = ApiRequest {
            model: "claude-opus-5-5".into(),
            max_tokens: 0,
            system: None,
            messages: vec![base_msg.clone()],
            tools: None,
            metadata: None,
            thinking: Some(ApiThinking::Adaptive {
                display: Some("summarized"),
                block_binding: None,
            }),
            output_config: Some(ApiOutputConfig {
                effort: "xhigh".into(),
            }),
            temperature: None,
            service_tier: None,
            stream: false,
        };
        assert_eq!(prewarm_rejection(&adaptive), None);

        let budget = ApiRequest {
            thinking: Some(ApiThinking::Enabled {
                budget_tokens: 4096,
            }),
            ..adaptive
        };
        assert!(prewarm_rejection(&budget).is_some());
    }

    #[tokio::test]
    async fn warm_prompt_cache_sends_max_tokens_zero_non_streaming_and_parses_usage() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let captured = Arc::new(tokio::sync::Mutex::new(String::new()));
        let captured_srv = Arc::clone(&captured);
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 65536];
            let n = socket.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            *captured_srv.lock().await = req_text;

            let body = serde_json::json!({
                "id": "msg_warm_1",
                "type": "message",
                "role": "assistant",
                "model": "claude-opus-5-5",
                "content": [],
                "stop_reason": "max_tokens",
                "usage": {
                    "input_tokens": 2,
                    "output_tokens": 0,
                    "cache_read_input_tokens": 180000,
                    "cache_creation_input_tokens": 0,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 0,
                        "ephemeral_1h_input_tokens": 0
                    }
                }
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(resp.as_bytes()).await.unwrap();
        });

        let mut provider = AnthropicProvider::new();
        provider.direct_transport.oauth_api_url =
            Some(format!("http://{addr}/v1/messages?beta=true"));
        *provider.credential_mode.write().await = AnthropicCredentialMode::OAuth;
        *provider.credentials.write().await = Some(CachedCredentials {
            access_token: "test-oauth-token".into(),
            refresh_token: String::new(),
            expires_at: chrono::Utc::now().timestamp_millis() + 3_600_000,
        });
        *provider.model.write().unwrap() = "claude-opus-5-5".into();
        provider.oauth_preflight_done.store(true, Ordering::Relaxed);

        let messages = vec![
            Message::user("first question"),
            Message::assistant_text("first answer"),
            Message::user("second question"),
        ];
        let outcome = provider
            .warm_prompt_cache(&messages, &[], "static system", "")
            .await;
        server.await.unwrap();

        match outcome {
            PromptCacheWarmOutcome::Warmed(usage) => {
                assert_eq!(usage.model, "claude-opus-5-5");
                assert_eq!(usage.input_tokens, 2);
                assert_eq!(usage.output_tokens, 0);
                assert_eq!(usage.cache_read_input_tokens, 180_000);
                assert_eq!(usage.cache_creation_input_tokens, 0);
            }
            other => panic!("expected Warmed, got {other:?}"),
        }

        let raw = captured.lock().await.clone();
        let body_str = raw.split("\r\n\r\n").nth(1).unwrap_or("");
        let parsed: serde_json::Value = serde_json::from_str(body_str).unwrap();
        assert_eq!(parsed["max_tokens"], 0);
        assert_eq!(parsed["stream"], false);
        assert_eq!(parsed["model"], "claude-opus-5-5");
    }
}
