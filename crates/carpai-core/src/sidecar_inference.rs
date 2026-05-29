//! Layer 1: Local implementation of InferenceBackend trait
//!
//! Wraps an HTTP client to call local or remote LLM inference endpoints
//! (Ollama, llama.cpp, OpenAI-compatible API).
//!
//! Implements the enterprise-grade InferenceBackend with routing, quota,
//! and fallback support.

use async_trait::async_trait;
use carpai_internal::*;
use carpai_internal::inference::{
    FinishReason, HealthState, HealthStatus, InferenceError, ModelCapability, ModelInfo,
    TokenChunk,
};
use carpai_internal::inference_backend::ModelProviderEntry;
use std::pin::Pin;
use std::sync::Arc;

use crate::completion::fallback::{AutoFallbackRouter, FallbackStrategy, InferenceTarget};

/// Layer 1: Sidecar inference backend that calls an external LLM API
pub struct SidecarInferenceBackend {
    endpoint: String,
    api_key: Option<String>,
    model: String,
    client: reqwest::Client,
    /// Optional fallback router with configurable strategy
    fallback: Option<Arc<AutoFallbackRouter>>,
}

impl SidecarInferenceBackend {
    pub fn new(endpoint: String, api_key: Option<String>, model: String) -> Self {
        Self::with_fallback(endpoint, api_key, model, None)
    }

    /// Create with optional fallback router for model selection and failover
    pub fn with_fallback(
        endpoint: String,
        api_key: Option<String>,
        model: String,
        fallback: Option<Arc<AutoFallbackRouter>>,
    ) -> Self {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .unwrap_or_default();
        Self {
            endpoint,
            api_key,
            model,
            client,
            fallback,
        }
    }

    /// Create from ProviderConfig
    pub fn from_config(config: &crate::config::ProviderConfig) -> Self {
        let endpoint = config
            .endpoint
            .clone()
            .unwrap_or_else(|| "http://localhost:11434".into());
        let model = config
            .model
            .clone()
            .unwrap_or_else(|| "qwen2.5-coder:7b".into());
        Self::new(endpoint, config.api_key.clone(), model)
    }
}

#[async_trait]
impl InferenceBackend for SidecarInferenceBackend {
    async fn complete_chat(
        &self,
        request: ChatCompletionRequest,
    ) -> Result<ChatCompletionResponse, InferenceError> {
        // 🔗 Integration: use enhanced fallback strategy for model selection
        // If fallback router is configured, select_best_model() uses
        // cost/latency-aware strategy instead of simple failover.
        let effective_model = if let Some(ref fallback) = self.fallback {
            let fb = fallback.as_ref();
            match fb.select_best_model().await {
                InferenceTarget::Local { model } => model,
                InferenceTarget::Cloud { model, .. } => model,
            }
        } else if request.model.is_empty() || request.model == "auto" {
            self.model.clone()
        } else {
            request.model.clone()
        };

        // Build OpenAI-compatible request
        let body = serde_json::json!({
            "model": effective_model,
            "messages": request.messages.iter().map(|msg| {
                let content = match &msg.content {
                    ChatContent::Text(t) => t.clone(),
                    ChatContent::Parts(parts) => parts.iter()
                        .filter_map(|p| p.text.as_ref())
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" "),
                };
                serde_json::json!({
                    "role": match msg.role {
                        ChatRole::System => "system",
                        ChatRole::User => "user",
                        ChatRole::Assistant => "assistant",
                        ChatRole::Tool => "tool",
                    },
                    "content": content,
                })
            }).collect::<Vec<_>>(),
            "max_tokens": request.max_tokens.unwrap_or(4096),
            "temperature": request.temperature.unwrap_or(0.7),
            "stop": request.stop,
        });

        let url = format!("{}/v1/chat/completions", self.endpoint.trim_end_matches('/'));
        let mut req = self.client.post(&url).json(&body);
        if let Some(ref key) = self.api_key {
            req = req.header("Authorization", format!("Bearer {}", key));
        }

        let response = req
            .send()
            .await
            .map_err(|e| InferenceError::ApiError {
                status: 0,
                message: format!("Request failed: {}", e),
            })?;

        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(InferenceError::ApiError {
                status: status.as_u16(),
                message: text,
            });
        }

        let json: serde_json::Value = response
            .json()
            .await
            .map_err(|e| InferenceError::Internal(e.into()))?;

        let model = json["model"].as_str().unwrap_or(&self.model).to_string();
        let text = json["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let prompt_tokens = json["usage"]["prompt_tokens"].as_u64().unwrap_or(0) as usize;
        let completion_tokens = json["usage"]["completion_tokens"].as_u64().unwrap_or(0) as usize;

        Ok(ChatCompletionResponse {
            id: format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()),
            object: "chat.completion".into(),
            created: chrono::Utc::now().timestamp() as u64,
            model,
            choices: vec![Choice {
                index: 0,
                message: ChatMessage {
                    role: ChatRole::Assistant,
                    content: ChatContent::Text(text),
                    name: None,
                },
                finish_reason: FinishReason::Stop,
                logprobs: None,
            }],
            usage: CompletionTokenUsage {
                prompt_tokens,
                completion_tokens,
                total_tokens: prompt_tokens + completion_tokens,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
            },
            provider: Some("local".into()),
            fallback_info: None,
        })
    }

    async fn stream_chat(
        &self,
        request: ChatCompletionRequest,
    ) -> Result<
        Box<dyn tokio_stream::Stream<Item = Result<StreamChunk, InferenceError>> + Send>,
        InferenceError,
    > {
        // Non-streaming fallback: complete and wrap in a single-chunk stream
        let response = self.complete_chat(request).await?;
        let text = match &response.choices.first() {
            Some(c) => match &c.message.content {
                ChatContent::Text(t) => t.clone(),
                _ => String::new(),
            },
            None => String::new(),
        };

        let chunks: Vec<Result<StreamChunk, InferenceError>> = vec![
            Ok(StreamChunk {
                chunk_type: StreamChunkType::ContentDelta,
                index: 0,
                delta: Some(text),
                finish_reason: None,
                usage: None,
            }),
            Ok(StreamChunk {
                chunk_type: StreamChunkType::Finish,
                index: 0,
                delta: None,
                finish_reason: Some(FinishReason::Stop),
                usage: Some(response.usage),
            }),
        ];

        Ok(Box::new(tokio_stream::iter(chunks)))
    }

    async fn list_models_with_routing(
        &self,
    ) -> Result<Vec<RoutedModelInfo>, InferenceError> {
        Ok(vec![RoutedModelInfo {
            model: ModelInfo {
                id: self.model.clone(),
                name: self.model.clone(),
                context_length: 32768,
                capabilities: vec![ModelCapability::ChatCompletion, ModelCapability::CodeCompletion],
                available: true,
            },
            providers: vec![ModelProviderEntry {
                provider: "local".into(),
                endpoint: Some(self.endpoint.clone()),
                weight: 1,
                healthy: true,
            }],
            cost_per_1k_input: 0.0,
            cost_per_1k_output: 0.0,
            avg_latency_ms: 0.0,
            success_rate: 1.0,
            routing_priority: 1,
            supports_function_calling: true,
            supports_thinking: false,
            context_window: 32768,
        }])
    }

    async fn select_model(
        &self,
        _constraints: &ModelSelectionConstraints,
    ) -> Result<String, InferenceError> {
        Ok(self.model.clone())
    }

    async fn get_quota_usage(&self, _user_id: &str) -> Result<QuotaUsage, InferenceError> {
        // Local mode: no quota enforcement
        Ok(QuotaUsage {
            user_id: "local".into(),
            tokens_used: 0,
            token_limit: u64::MAX,
            requests_used: 0,
            request_limit: u64::MAX,
            period_start: chrono::Utc::now(),
            period_end: chrono::Utc::now(),
            reset_in_secs: 0,
        })
    }

    async fn record_usage(
        &self,
        _user_id: &str,
        _usage: &CompletionTokenUsage,
        _model: &str,
    ) -> Result<(), InferenceError> {
        Ok(())
    }

    fn base_engine(&self) -> Arc<dyn InferenceEngine> {
        // Simple stub — production codebase uses jcode-provider-core
        Arc::new(StubEngine {
            model: self.model.clone(),
        })
    }
}

/// Minimal InferenceEngine stub for base_engine() requirement
struct StubEngine {
    model: String,
}

#[async_trait]
impl InferenceEngine for StubEngine {
    async fn infer(&self, request: InferenceRequest) -> Result<InferenceResponse, InferenceError> {
        Ok(InferenceResponse {
            text: format!("[STUB] Model: {}, Prompt length: {}", self.model, request.prompt.len()),
            model: self.model.clone(),
            usage: TokenUsage {
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
            },
            finish_reason: FinishReason::Stop,
            logprobs: None,
        })
    }

    async fn stream_infer(
        &self,
        _request: InferenceRequest,
    ) -> Result<Pin<Box<dyn tokio_stream::Stream<Item = Result<TokenChunk, InferenceError>> + Send>>, InferenceError> {
        Err(InferenceError::ModelNotLoaded("streaming not supported in stub".into()))
    }

    fn list_models(&self) -> Vec<ModelInfo> {
        vec![ModelInfo {
            id: self.model.clone(),
            name: self.model.clone(),
            context_length: 32768,
            capabilities: vec![ModelCapability::ChatCompletion],
            available: true,
        }]
    }

    fn health_check(&self) -> HealthStatus {
        HealthStatus {
            status: HealthState::Healthy,
            loaded_models: vec![self.model.clone()],
            memory_usage_mb: 0.0,
            gpu_utilization: None,
            uptime_secs: 0,
        }
    }

    fn estimate_tokens(&self, text: &str) -> usize {
        text.len() / 4
    }
}
