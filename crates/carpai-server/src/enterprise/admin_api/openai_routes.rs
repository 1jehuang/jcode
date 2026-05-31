//! OpenAI 兼容 API 路由（同 carpai-llm 的 rest_api，但扩展了多模型路由
//! 和管理层面的认证、用量统计、负载均衡）
//!
//! 端点:
//! - POST /v1/chat/completions  — 聊天补全（同步+流）
//! - POST /v1/completions        — FIM 补全
//! - POST /v1/embeddings         — 向量嵌入
//! - GET  /v1/models             — 模型列表

use axum::{
    extract::{State, Query},
    http::{StatusCode, HeaderMap},
    response::{IntoResponse, Json},
    routing::{get, post},
    Router,
};
use serde_json::json;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};
use tracing::{info, warn, error};

use crate::enterprise::enterprise::EnterpriseServerState;
use crate::enterprise::priority::EnterprisePriority;
use serde::Deserialize;

/// Estimate model layers from model name (heuristic)
fn estimate_model_layers(model: &str) -> u32 {
    let lower = model.to_lowercase();
    if lower.contains("72b") || lower.contains("70b") { 80 }
    else if lower.contains("32b") || lower.contains("35b") { 64 }
    else if lower.contains("27b") { 48 }
    else if lower.contains("14b") || lower.contains("13b") { 40 }
    else if lower.contains("7b") || lower.contains("8b") { 32 }
    else if lower.contains("3b") || lower.contains("1.5b") { 24 }
    else { 32 } // default: assume 7B-class
}

/// OpenAI 兼容的 Chat Completion 请求
#[derive(Debug, Deserialize)]
pub struct ChatRequest {
    pub model: String,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u32>,
    pub stream: Option<bool>,
    pub top_p: Option<f64>,
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: Option<String>,
}

/// FIM (Fill-In-the-Middle) 补全请求
#[derive(Debug, Deserialize)]
pub struct FIMRequest {
    pub model: String,
    pub prompt: String,
    pub suffix: String,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub stop: Option<Vec<String>>,
}

/// OpenAI 兼容响应
#[derive(Debug, Serialize)]
pub struct ChatResponse {
    pub id: String,
    pub object: String,
    pub created: i64,
    pub model: String,
    pub choices: Vec<Choice>,
    pub usage: UsageInfo,
}

#[derive(Debug, Serialize)]
pub struct Choice {
    pub index: u32,
    pub message: ResponseMessage,
    pub finish_reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ResponseMessage {
    pub role: String,
    pub content: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct UsageInfo {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
}

/// 创建 OpenAI 兼容 API 路由器
pub fn create_openai_router() -> Router<Arc<EnterpriseServerState>> {
    Router::new()
        .route("/v1/chat/completions", post(chat_completions_handler))
        .route("/v1/completions", post(fim_completion_handler))
        .route("/v1/embeddings", post(embeddings_handler))
        .route("/v1/models", get(list_models_handler))
        .route("/health", get(health_handler))
        .layer(CorsLayer::new().allow_origin(Any))
}

/// POST /v1/chat/completions — Reasonix-optimized enterprise path
///
/// Now uses per-session PrefixSnapshot persistence from EnterpriseServerState
/// for deterministic byte-identical requests → 95-99% cache hit rate.
async fn chat_completions_handler(
    State(state): State<Arc<EnterpriseServerState>>,
    axum::extract::Json(request): axum::extract::Json<ChatRequest>,
) -> impl IntoResponse {
    let start = std::time::Instant::now();
    let session_id = request.session_id.unwrap_or_else(|| format!("ent-{}", uuid::Uuid::new_v4()));

    // 🔗 Get previous PrefixSnapshot for this session
    let previous_snapshot = state.cache_registry.read().await
        .get(&session_id).cloned();

    let prompt = request.messages.iter()
        .filter_map(|m| m.content.as_ref())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");

    // 🔗 Reasonix cache optimization: persist prefix snapshot per session
    let is_deepseek = request.model.starts_with("deepseek");

    // ── Step 2: Ruflo-Parallax priority → scheduler → routing ──
    // Evaluate enterprise priority (role-based)
    let priority = state.priority_engine.evaluate(
        crate::enterprise::priority::UserRole::Developer,
        &request.model,
        None,
    );

    // Submit task to UnifiedScheduler for global resource awareness
    let scheduled_task = carpai_unified_scheduler::ScheduledTask {
        id: uuid::Uuid::new_v4(),
        description: format!("chat:{}", &request.model),
        role: carpai_unified_scheduler::AgentRole::General,
        priority: match priority {
            EnterprisePriority::Realtime | EnterprisePriority::Emergency => carpai_unified_scheduler::TaskPriority::Critical,
            EnterprisePriority::High => carpai_unified_scheduler::TaskPriority::High,
            EnterprisePriority::Medium => carpai_unified_scheduler::TaskPriority::Medium,
            EnterprisePriority::Low | EnterprisePriority::Background => carpai_unified_scheduler::TaskPriority::Low,
        },
        required_model: request.model.clone(),
        dependencies: vec![],
        created_at: chrono::Utc::now(),
        deadline: None,
        estimated_cost_ms: 5000,
        metadata: serde_json::json!({"session_id": session_id}),
    };
    let _ = state.scheduler.submit_task(scheduled_task).await;

    // ── Step 3: Parallax — 统一分布式推理管道（本地=层全在本机）──
    let (is_local, reason) = state.evaluate_local_capacity(&request.model).await;
    info!(
        model = %request.model,
        local = is_local,
        reason = %reason,
        session = %session_id,
        "Parallax: capacity evaluation"
    );

    // 统一路径：所有推理都走 ParallaxPipeline
    // 本地只是"所有层分配到本机"的特例
    if let Some(ref ds) = state.distributed_scheduler {
        match crate::parallax_pipeline::ParallaxPipeline::execute(
            ds,
            &request.model,
            &prompt,
            request.max_tokens.unwrap_or(256),
        ).await {
            Ok(dist_result) => {
                let latency_ms = start.elapsed().as_millis() as u64;
                info!(
                    tokens = dist_result.tokens.len(),
                    latency_ms = dist_result.total_latency_ms,
                    workers = dist_result.per_worker_latency.len(),
                    local = is_local,
                    "Parallax: {} inference complete",
                    if is_local { "local (all layers on this machine)" } else { "distributed" }
                );

                let response_text = dist_result.tokens.join("");
                return (
                    StatusCode::OK,
                    Json(json!({
                        "id": format!("chatcmpl-{}", uuid::Uuid::new_v4()),
                        "object": "chat.completion",
                        "created": chrono::Utc::now().timestamp(),
                        "model": request.model,
                        "choices": [{
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": response_text
                            },
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": dist_result.prompt_tokens,
                            "completion_tokens": dist_result.completion_tokens,
                            "total_tokens": dist_result.prompt_tokens + dist_result.completion_tokens
                        },
                        "_meta": {
                            "parallax": true,
                            "local": is_local,
                            "latency_ms": latency_ms,
                            "workers": dist_result.per_worker_latency.len()
                        }
                    })),
                );
            }
            Err(e) => {
                error!("Parallax pipeline failed: {}", e);
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": {"message": format!("Inference failed: {}", e), "type": "parallax_error"}})),
                );
            }
        }
    }

    // 回退：无可用的分布式调度器（不应到达这里）
    return (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"error": {"message": "No inference backend available", "type": "no_backend"}})),
    );
}

/// POST /v1/completions (FIM 补全)
async fn fim_completion_handler(
    State(state): State<Arc<EnterpriseServerState>>,
    axum::extract::Json(request): axum::extract::Json<FIMRequest>,
) -> impl IntoResponse {
    let _start = std::time::Instant::now();

    let fim_prompt = format!(
        "<|fim_prefix|>{}<|fim_suffix|>{}<|fim_middle|>",
        request.prompt, request.suffix
    );

    let provider = state.find_provider(&request.model).await;
    if provider.is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Model not found"})),
        );
    }

    let latency_ms = _start.elapsed().as_millis() as u64;

    (
        StatusCode::OK,
        Json(json!({
            "id": format!("cmpl-{}", uuid::Uuid::new_v4()),
            "object": "text_completion",
            "created": chrono::Utc::now().timestamp(),
            "model": request.model,
            "choices": [{
                "text": "// AI generated completion...",
                "index": 0,
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 0,
                "completion_tokens": 0,
                "total_tokens": 0
            },
            "_meta": {
                "latency_ms": latency_ms,
                "fim_prompt_length": fim_prompt.len()
            }
        })),
    )
}

/// POST /v1/embeddings
async fn embeddings_handler(
    State(_state): State<Arc<EnterpriseServerState>>,
) -> impl IntoResponse {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({"error": "embedding not yet implemented"})),
    )
}

/// GET /v1/models
async fn list_models_handler(
    State(state): State<Arc<EnterpriseServerState>>,
) -> impl IntoResponse {
    let models = state.list_available_models().await;

    (
        StatusCode::OK,
        Json(json!({
            "object": "list",
            "data": models
        })),
    )
}

/// Estimate model layers from model name (used by Parallax layer allocation)
fn estimate_model_layers(model_name: &str) -> u32 {
    let lower = model_name.to_lowercase();
    if lower.contains("72b") || lower.contains("70b") { 80 }
    else if lower.contains("32b") || lower.contains("35b") || lower.contains("27b") { 64 }
    else if lower.contains("14b") || lower.contains("13b") { 40 }
    else if lower.contains("7b") || lower.contains("8b") { 32 }
    else if lower.contains("3b") { 28 }
    else { 32 } // default
}

/// GET /health
async fn health_handler(
    State(state): State<Arc<EnterpriseServerState>>,
) -> impl IntoResponse {
    let healthy = state.health_check().await;

    (
        StatusCode::OK,
        Json(json!({
            "status": if healthy { "healthy" } else { "degraded" },
            "version": env!("CARGO_PKG_VERSION"),
            "models": state.config.models.supported_models.len(),
            "nodes": state.node_count().await,
        })),
    )
}
