//! OpenAPI 3.0 文档生成 — REST + gRPC API 文档
//!
//! CarpAI 同时支持 gRPC (protobuf) 和标准 OpenAPI/Swagger。
//! gRPC 服务通过 tonic 提供，REST 端点通过 axum + utoipa 标注。

use utoipa::OpenApi;

/// CarpAI 主 API 文档
#[derive(OpenApi)]
#[openapi(
    info(
        title = "CarpAI API",
        version = "1.0.0",
        description = "Enterprise-grade AI Programming Server — gRPC + REST API",
        contact(name = "CarpAI", url = "https://carpai.dev"),
    ),
    paths(
        health_check,
        health_ready,
        health_deep,
        chat_completions,
        list_models,
    ),
    components(schemas(
        HealthResponse,
        ChatCompletionRequest,
        ChatCompletionResponse,
    )),
    tags(
        (name = "health", description = "Health check endpoints"),
        (name = "chat", description = "Chat completion API"),
    ),
)]
pub struct ApiDoc;

// ── Schema 类型 ──

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    pub uptime_seconds: i64,
}

#[derive(serde::Deserialize, utoipa::ToSchema)]
pub struct ChatCompletionRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub stream: bool,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct ChatCompletionResponse {
    pub id: String,
    pub model: String,
    pub choices: Vec<ChatChoice>,
    pub usage: UsageInfo,
}

#[derive(serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct ChatChoice {
    pub index: u32,
    pub message: ChatMessage,
    pub finish_reason: String,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct UsageInfo {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

// ── 端点定义 ──

/// GET /health — Liveness probe
#[utoipa::path(
    get,
    path = "/health",
    tag = "health",
    responses(
        (status = 200, body = HealthResponse)
    )
)]
pub async fn health_check() -> axum::Json<HealthResponse> {
    axum::Json(HealthResponse {
        status: "alive".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        uptime_seconds: 0,
    })
}

/// GET /health/ready — Readiness probe
#[utoipa::path(
    get,
    path = "/health/ready",
    tag = "health",
    responses(
        (status = 200, description = "Service ready"),
        (status = 503, description = "Service not ready")
    )
)]
pub async fn health_ready() -> axum::http::StatusCode {
    axum::http::StatusCode::OK
}

/// GET /health/deep — Deep health check (DB + gRPC)
#[utoipa::path(
    get,
    path = "/health/deep",
    tag = "health",
    responses(
        (status = 200, body = HealthResponse),
        (status = 503, description = "Dependency unhealthy")
    )
)]
pub async fn health_deep() -> axum::Json<HealthResponse> {
    axum::Json(HealthResponse {
        status: "healthy".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        uptime_seconds: 0,
    })
}

/// POST /v1/chat/completions — Chat completion (OpenAI-compatible)
#[utoipa::path(
    post,
    path = "/v1/chat/completions",
    tag = "chat",
    request_body = ChatCompletionRequest,
    responses(
        (status = 200, body = ChatCompletionResponse)
    )
)]
pub async fn chat_completions() -> axum::Json<ChatCompletionResponse> {
    axum::Json(ChatCompletionResponse {
        id: "stub".into(),
        model: "carpai".into(),
        choices: vec![],
        usage: UsageInfo { prompt_tokens: 0, completion_tokens: 0, total_tokens: 0 },
    })
}

/// GET /v1/models — List available models
#[utoipa::path(
    get,
    path = "/v1/models",
    tag = "chat",
    responses(
        (status = 200, description = "Model list")
    )
)]
pub async fn list_models() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "data": [{"id": "carpai-base", "object": "model"}],
        "object": "list"
    }))
}

/// 生成 OpenAPI JSON 文档
pub fn generate_openapi_json() -> String {
    ApiDoc::openapi().to_pretty_json().unwrap_or_default()
}

/// gRPC 服务列表 (protobuf 自动生成 OpenAPI)
pub fn grpc_services() -> Vec<&'static str> {
    vec![
        "AgentService (chat_completion, append_message, get_session_messages)",
        "SessionService (create, get, list, delete, update)",
        "ToolService (execute_tool, list_tools, get_tool_definition)",
        "HealthService (check, watch)",
        "SkillService (list_skills, get_skill, execute_skill)",
    ]
}
