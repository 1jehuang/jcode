//! REST API handlers — community edition (enterprise routes in enterprise/admin_api/)

use crate::service::context::ServerContext;
use axum::{
    Router,
    extract::State,
    http::StatusCode,
    response::Json,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub fn router_with_ctx(ctx: Arc<ServerContext>) -> Router {
    Router::new()
        .route("/chat/completions", post(chat_completions))
        .route("/health", get(health_check))
        .with_state(ctx)
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct ChatRequest {
    model: String,
    messages: Vec<ChatMsg>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    max_tokens: Option<u32>,
    #[serde(default)]
    temperature: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct ChatMsg {
    role: String,
    content: String,
}

#[derive(Debug, Serialize)]
struct ChatResponse {
    id: String,
    object: String,
    created: i64,
    model: String,
    choices: Vec<Choice>,
}

#[derive(Debug, Serialize)]
struct Choice {
    index: u32,
    message: RespMsg,
    finish_reason: String,
}

#[derive(Debug, Serialize)]
struct RespMsg {
    role: String,
    content: String,
}

async fn chat_completions(
    State(ctx): State<Arc<ServerContext>>,
    axum::extract::Json(req): axum::extract::Json<ChatRequest>,
) -> Result<Json<ChatResponse>, (StatusCode, String)> {
    let user_msg = req.messages.iter()
        .find(|m| m.role == "user")
        .map(|m| m.content.clone())
        .unwrap_or_default();

    let output = carpai_core::execute_agent_turn(&ctx.agent_ctx, &user_msg).await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(ChatResponse {
        id: format!("chatcmpl-{}", uuid::Uuid::new_v4()),
        object: "chat.completion".into(),
        created: chrono::Utc::now().timestamp(),
        model: req.model,
        choices: vec![Choice {
            index: 0,
            message: RespMsg {
                role: "assistant".into(),
                content: output.text,
            },
            finish_reason: "stop".into(),
        }],
    }))
}

async fn health_check() -> &'static str { "OK" }
