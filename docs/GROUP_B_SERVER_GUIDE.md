# 🔧 Group B (Server Team) 执行手册 v4.1.1

> **团队**: Group B | **负责**: Batch 6a + 6b (carpai-server)
> **人数**: 1-2 人 | **总工期**: 10 天 (Day 1-10)
> **并行策略**: 前3天预工作 → Day 8-10 正式搬迁
> **关键优势**: 可完全独立开发，只需最后集成

---

## 📊 **Group B 角色定位**

### 你们在整体架构中的位置

```
═══════════════════════════════════════════════════════════
                    并行执行时间线
═══════════════════════════════════════════════════════════

Group A (Core):   ████████████████████████████░░░░░░░░░
                   Day 1-10: Batch 1→2→3a→3b→4→5

Group B (Server):  ░░░░░░████████░░░░░░█████████████████
                   Day 1-3:  预工作 (proto+auth框架)
                   Day 4-7:  ⏸️ 等待 (Mock接口+测试)
                   Day 8-9:  🔴 Batch 6a (Server Core)
                   Day 10:    Batch 6b (Enterprise)

Group C (CLI):    █████████████████████████░░░░░░░░░░░
                   Day 1-8:  Batch 7 (TUI+CLI, 完全独立)

═══════════════════════════════════════════════════════════
```

### 🎯 **核心职责**

```
┌─────────────────────────────────────────────────────┐
│              carpai-server (你们的领地!)            │
│                                                     │
│  ┌──────────┐  ┌──────────┐  ┌──────────────────┐  │
│  │ gRPC     │  │ REST     │  │  Auth & Security │  │
│  │ Server   │  │ (OpenAI  │  │                  │  │
│  │ (947行!) │  │ 兼容)    │  │ OAuth/OIDC/SAML  │  │
│  └──────────┘  └──────────┘  │ JWT/RBAC        │  │
│                               └──────────────────┘  │
│  ┌──────────┐  ┌──────────┐  ┌──────────────────┐  │
│  │ Enterprise│  │ Observab.│  │  Transport      │  │
│  │ (多租户) │  │ Metrics  │  │  WebSocket      │  │
│  └──────────┘  └──────────┘  └──────────────────┘  │
│                                                     │
│  依赖: carpai-core (通过 trait object 动态注入)     │
═══════════════════════════════════════════════════════
```

---

## ⏰ **10 天详细计划**

### **Phase 1: 预工作阶段 (Day 1-3)** 🆕 **可立即开始!**

#### **Day 1: 架构设计与 Proto 定义**

**目标**: 设计完整的 gRPC/REST API 契约（不依赖 carpai-core 实现）

##### Task 1.1: 创建 Server 骨架目录结构

```bash
# 确认当前结构
ls -la crates/carpai-server/src/

# 应该已有:
# ├── main.rs
# ├── lib.rs
# ├── config.rs
# └── app.rs

# 需要创建的新目录:
mkdir -p crates/carpai-server/src/{grpc,rest,ws,auth,security,observability}
```

##### Task 1.2: 设计 gRPC Proto 文件

**文件**: `crates/carpai-server/proto/carpai.proto`

```protobuf
syntax = "proto3";

package carpai;

// ═════════════════════════════════════════════════════
// Core Services (v4.1.1 - Server API Contract)
// ═════════════════════════════════════════════════════

service CarpAIService {
  // Session Management
  rpc CreateSession(CreateSessionRequest) returns (CreateSessionResponse);
  rpc GetSession(GetSessionRequest) returns (GetSessionResponse);
  rpc ListSessions(ListSessionsRequest) returns (ListSessionsResponse);
  
  // Chat/Completion (核心推理接口)
  rpc Chat(ChatRequest) returns (stream ChatResponse);  // 流式
  rpc Complete(CompleteRequest) returns (CompleteResponse); // 同步
  
  // Agent Operations
  rpc ExecuteTool(ToolRequest) returns (ToolResponse);
  rpc PlanTask(PlanRequest) returns (PlanResponse);
  
  // Health Check
  rpc HealthCheck(HealthRequest) returns (HealthResponse);
}

// ═════════════════════════════════════════════════════
// Message Types
// ═════════════════════════════════════════════════════

message CreateSessionRequest {
  string user_id = 1;
  string mode = 2;  // "local" | "remote" | "enterprise"
  map<string, string> metadata = 3;
}

message CreateSessionResponse {
  string session_id = 1;
  string status = 2;  // "created" | "active"
  int64 created_at = 3;
}

message ChatRequest {
  string session_id = 1;
  repeated Message messages = 2;
  ChatOptions options = 3;
}

message ChatResponse {
  oneof content {
    ContentChunk chunk = 1;      // 流式chunk
    ErrorResponse error = 2;       // 错误响应
    StatusUpdate status = 3;      // 状态更新
  }
  int64 timestamp = 4;
}

message CompleteRequest {
  string session_id = 1;
  repeated Message messages = 2;
  CompletionOptions options = 3;
}

message CompleteResponse {
  string content = 1;
  string finish_reason = 2;  // "stop" | "length" | "tool_use"
  TokenUsage usage = 3;
  int64 latency_ms = 4;
}

// ... (更多 message types见完整 proto 文件)
```

**✅ 关键**: 这个 proto 文件定义了 **Server 对外暴露的所有 API 契约**
- 不依赖 `carpai-core` 的具体实现
- Group A 必须实现这些 interface
- 你们可以先写 Server 端代码，用 **Mock** 替代真实实现

##### Task 1.3: 设计 REST API (OpenAI Compatible)

**文件**: `crates/carpai-server/src/rest/routes.rs` (骨架)

```rust
use axum::{Router, extract::Json};
use serde::{Deserialize, Serialize};

/// OpenAI-compatible REST API endpoints
pub fn build_rest_routes() -> Router {
    Router::new()
        // Chat Completions (兼容 OpenAI API)
        .route("/v1/chat/completions", post(chat_completions))
        
        // Models endpoint
        .route("/v1/models", get(list_models))
        
        // Sessions (CarpAI 扩展)
        .route("/v1/sessions", post(create_session))
        .route("/v1/sessions/:id", get(get_session))
        
        // Health check
        .route("/health", get(health_check))
}

#[derive(Deserialize)]
struct ChatCompletionRequest {
    model: String,
    messages: Vec<ChatMessage>,
    stream: Option<bool>,  // 是否流式
    temperature: Option<f32>,
    max_tokens: Option<u32>,
}

#[derive(Serialize)]
struct ChatCompletionResponse {
    id: String,
    object: String,  // "chat.completion"
    created: i64,
    model: String,
    choices: Vec<Choice>,
    usage: Usage,
}
// ... (完整实现在后续步骤)
```

**📝 Day 1 产出物**:
- [x] `proto/carpai.proto` 完整定义 (~200 行)
- [x] `src/rest/routes.rs` API 路由骨架
- [x] Server 目录结构搭建完成

---

#### **Day 2: Auth 框架与安全层**

**目标**: 实现 OAuth/OIDC/JWT 认证框架（可独立于 core 开发）

##### Task 2.1: Auth 模块架构设计

```rust
// crates/carpai-server/src/auth/mod.rs

pub mod oauth;
pub mod jwt;
pub mod rbac;
pub mod api_key;

use anyhow::Result;
use axum::extract::Extension;
use serde::{Deserialize, Serialize};

/// Authentication configuration
#[derive(Debug, Clone, Deserialize)]
pub struct AuthConfig {
    /// JWT secret key (for signing)
    pub jwt_secret: String,
    /// Token expiration (hours)
    pub token_expiry_hours: u64,
    
    /// OAuth providers
    pub github: OAuthProviderConfig,
    pub google: OAuthProviderConfig,
    
    /// Enterprise features
    pub oidc: Option<OidcConfig>,
    pub saml: Option<SamlConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OAuthProviderConfig {
    pub client_id: String,
    pub client_secret: String,
    pub redirect_url: String,
}

/// Authenticated user context
#[derive(Debug, Clone, Serialize)]
pub struct AuthUser {
    pub user_id: String,
    pub email: String,
    pub roles: Vec<String>,       // ["admin", "user", "viewer"]
    pub tenant_id: Option<String>, // Multi-tenant support
    pub permissions: Vec<String>,  // ["session:read", "agent:execute"]
}

/// JWT Token claims
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    sub: String,           // user_id
    exp: usize,            // expiry timestamp
    iat: usize,            // issued at
    roles: Vec<String>,
    tenant_id: Option<String>,
}
```

##### Task 2.2: 实现 JWT 中间件

```rust
// crates/carpai-server/src/auth/jwt.rs

use jsonwebtoken::{encode, decode, Header, Validation, EncodingKey, DecodingKey};
use crate::auth::{AuthUser, Claims};
use axum::{
    http::{header::AUTHORIZATION, StatusCode},
    response::{IntoResponse, Response},
    extract::Request,
    Extension,
};
use std::sync::Arc;

pub struct JwtMiddleware {
    encoding_key: EncodingKey,
    decoding_key: DecodingKey,
    validation: Validation,
}

impl JwtMiddleware {
    pub fn new(secret: &[u8]) -> Self {
        let validation = Validation::default()
            .validate_exp(true)
            .iss("carpai-server");
            
        Self {
            encoding_key: EncodingKey::from_secret(secret),
            decoding_key: DecodingKey::from_secret(secret),
            validation,
        }
    }
    
    /// Generate JWT token for user
    pub fn generate_token(&self, user: &AuthUser, expiry_hours: u64) -> Result<String> {
        let now = chrono::Utc::now().timestamp() as usize;
        let claims = Claims {
            sub: user.user_id.clone(),
            exp: now + (expiry_hours * 3600),
            iat: now,
            roles: user.roles.clone(),
            tenant_id: user.tenant_id.clone(),
        };
        
        encode(&Header::default(), &claims, &self.encoding_key)
            .map_err(|e| anyhow::anyhow!(e))
    }
    
    /// Validate JWT from request and extract user
    pub async fn extract_user(&self, req: Request) -> Result<AuthUser, Response> {
        let auth_header = req
            .headers()
            .get(AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .ok_or_else(|| {
                // Return 401 Unauthorized
                (StatusCode::UNAUTHORIZED, "Missing Authorization header").into_response()
            })?;
        
        let token = auth_header
            .strip_prefix("Bearer ")
            .ok_or_else(|| {
                (StatusCode::UNAUTHORIZED, "Invalid Bearer format").into_response()
            })?;
        
        let token_data = decode::<Claims>(
            token,
            &self.decoding_key,
            &self.validation,
        ).map_err(|_| {
            (StatusCode::UNAUTHORIZED, "Invalid or expired token").into_response()
        })?;
        
        // TODO: Load full user info from database
        Ok(AuthUser {
            user_id: token_data.claims.sub,
            email: "".to_string(),  // Load from DB
            roles: token_data.claims.roles,
            tenant_id: token_data.claims.tenant_id,
            permissions: vec![],
        })
    }
}

/// Axum extractor for authenticated user
pub struct CurrentUser(pub AuthUser);

#[axum::async_trait]
impl<S> FromRequestParts<S> for CurrentUser
where
    S: Sync + Send,
{
    type Rejection = Response;
    
    async fn from_request_parts(parts: &mut axum::http::request::Parts, _state: &S) -> Result<Self, Self::Rejection> {
        // Extract JwtMiddleware from extensions
        let jwt_ext = parts.extensions.get::<JwtMiddleware>()
            .cloned()
            .ok_or_else(|| {
                (StatusCode::INTERNAL_SERVER_ERROR, "JwtMiddleware not installed").into_response()
            })?;
        
        // Build a fake Request to reuse extract_user logic
        // (simplified - in production use proper middleware chain)
        Err((StatusCode::NOT_IMPLEMENTED, "TODO").into_response())
    }
}
```

##### Task 2.3: RBAC 权限控制

```rust
// crates/carpai-server/src/auth/rbac.rs

use crate::auth::AuthUser;

/// Permission levels
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum PermissionLevel {
    None = 0,
    Read = 1,
    Write = 2,
    Admin = 3,
}

/// RBAC permission matrix
pub struct RbacMatrix {
    rules: Vec<RbacRule>,
}

struct RbacRule {
    resource: String,      // "session", "agent", "config"
    action: String,        // "read", "write", "delete", "admin"
    required_level: PermissionLevel,
}

impl RbacMatrix {
    pub fn new() -> Self {
        Self {
            rules: vec![
                // Session permissions
                RbacRule { resource: "session".to_string(), action: "read".to_string(), required_level: PermissionLevel::Read },
                RbacRule { resource: "session".to_string(), action: "write".to_string(), required_level: PermissionLevel::Write },
                RbacRule { resource: "session".to_string(), action: "admin".to_string(), required_level: PermissionLevel::Admin },
                
                // Agent permissions (dangerous!)
                RbacRule { resource: "agent".to_string(), action: "execute".to_string(), required_level: PermissionLevel::Write },
                RbacRule { resource: "agent".to_string(), action: "admin".to_string(), required_level: PermissionLevel::Admin },
                
                // Config permissions (admin only)
                RbacRule { resource: "config".to_string(), action: "read".to_string(), required_level: PermissionLevel::Admin },
                RbacRule { resource: "config".to_string(), action: "write".to_string(), required_level: PermissionLevel::Admin },
            ],
        }
    }
    
    /// Check if user has required permission
    pub fn check_permission(&self, user: &AuthUser, resource: &str, action: &str) -> bool {
        let required = self.rules.iter()
            .find(|r| r.resource == resource && r.action == action)
            .map(|r| r.required_level)
            .unwrap_or(PermissionLevel::Admin); // Default to admin
        
        let user_level = self.get_user_max_level(user);
        user_level >= required
    }
    
    fn get_user_max_level(&self, user: &AuthUser) -> PermissionLevel {
        if user.roles.contains(&"admin".to_string()) {
            PermissionLevel::Admin
        } else if user.roles.contains(&"editor".to_string()) || user.roles.contains(&"user".to_string()) {
            PermissionLevel::Write
        } else {
            PermissionLevel::Read
        }
    }
}
```

**📝 Day 2 产出物**:
- [x] `src/auth/mod.rs` Auth 配置和类型定义
- [x] `src/auth/jwt.rs` JWT 中间件完整实现
- [x] `src/auth/rbac.rb` RBAC 权限矩阵
- [x] 单元测试: `cargo test auth -- --nocapture`

---

#### **Day 3: Mock 接口与测试框架**

**目标**: 创建 `carpai-core` 的 **Mock 实现**，使 Server 端可以独立开发和测试

##### Task 3.1: 定义 Trait Object 接口契约

这是 **Group A 和 Group B 的关键接口协议**！

```rust
// crates/carpai-server/src/core_bridge.rs
// 
// ⚠️ IMPORTANT: This file defines the contract between 
//    Group A (carpai-core implementors) and Group B (server users)
//
// Group A must implement these traits by end of Batch 5
// Group B can start coding against these interfaces NOW using mocks

use async_trait::async_trait;
use futures::Stream;
use std::sync::Arc;
use tokio_stream::wrappers::ReceiverStream;

// ═════════════════════════════════════════════════════
// Core Traits (from carpai-internal, re-exported here)
// ═════════════════════════════════════════════════════

pub use carpai_internal::{
    InferenceBackend,  // LLM inference trait
    ToolExecutor,      // Tool execution trait
    SessionStore,      // Session persistence trait
    EventBus,          // Event publishing trait
};

// ═════════════════════════════════════════════════════
// Extended Types used by Server
// ═════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: MessageRole,
    pub content: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionRequest {
    pub session_id: String,
    pub messages: Vec<Message>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub stream: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionResponse {
    pub content: String,
    pub finish_reason: String,
    pub usage: TokenUsage,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenUsage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamChunk {
    pub content: String,
    pub finish_reason: Option<String>,
    pub delta: Option<String>,  // Incremental text
}

// ═════════════════════════════════════════════════════
// Server-Side Aggregator (combines multiple backends)
// ═════════════════════════════════════════════════════

pub struct ServerCore {
    inference: Arc<dyn InferenceBackend>,
    tools: Arc<dyn ToolExecutor>,
    sessions: Arc<dyn SessionStore>,
    events: Arc<dyn EventBus>,
}

impl ServerCore {
    pub fn new(
        inference: Arc<dyn InferenceBackend>,
        tools: Arc<dyn ToolExecutor>,
        sessions: Arc<dyn SessionStore>,
        events: Arc<dyn EventBus>,
    ) -> Self {
        Self { inference, tools, sessions, events }
    }
    
    /// Route request to appropriate backend
    pub async fn complete(&self, req: CompletionRequest) -> Result<CompletionResponse> {
        self.inference.complete(req).await
    }
    
    /// Stream completion
    pub async fn stream_complete(
        &self,
        req: CompletionRequest,
    ) -> Result<Box<dyn Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
        self.inference.stream_complete(req).await
    }
}
```

##### Task 3.2: 创建 Mock 实现（用于独立开发/测试）

```rust
// crates/carpai-server/src/mock_core.rs

use super::core_bridge::*;
use std::collections::HashMap;
use std::sync::RwLock;
use tokio::sync::mpsc;
use futures::Stream;
use async_trait::async_trait;

/// Mock Inference Backend (returns predefined responses)
pub struct MockInferenceBackend {
    responses: RwLock<HashMap<String, String>>,  // prompt -> response
    latency_ms: u64,  // Simulated latency
}

impl MockInferenceBackend {
    pub fn new() -> Self {
        Self {
            responses: RwLock::new(HashMap::new()),
            latency_ms: 50,  // Default 50ms simulated latency
        }
    }
    
    /// Add a mock response for specific prompt prefix
    pub fn add_mock_response(&self, prompt_prefix: &str, response: &str) {
        self.responses.write().unwrap().insert(prompt_prefix.to_string(), response.to_string());
    }
    
    /// Set simulated latency
    pub fn set_latency(&self, ms: u64) {
        self.latency_ms = ms;
    }
}

#[async_trait]
impl InferenceBackend for MockInferenceBackend {
    async fn complete(&self, req: CompletionRequest) -> Result<CompletionResponse> {
        // Simulate network latency
        tokio::time::sleep(tokio::time::Duration::from_millis(self.latency_ms)).await;
        
        // Find matching mock response
        let user_message = req.messages.last()
            .map(|m| m.content.clone())
            .unwrap_or_default();
        
        let response = self.responses.read().unwrap()
            .iter()
            .find(|(prefix, _)| user_message.starts_with(prefix.as_str()))
            .map(|(_, resp)| resp.clone())
            .unwrap_or_else(|| {
                // Default mock response
                format!("Mock response for: {}", &user_message[..100.min(user_message.len())])
            });
        
        Ok(CompletionResponse {
            content: response,
            finish_reason: "stop".to_string(),
            usage: TokenUsage {
                prompt_tokens: 100,
                completion_tokens: response.len() as u32 / 4,  // Rough estimate
                total_tokens: 100 + (response.len() as u32 / 4),
            },
        })
    }
    
    async fn stream_complete(
        &self,
        req: CompletionRequest,
    ) -> Result<Box<dyn Stream<Item = Result<StreamChunk>> + Send + Unpin>> {
        let (tx, rx) = mpsc::channel::<Result<StreamChunk>>(64);
        
        // Spawn background task to simulate streaming
        let responses = self.responses.read().unwrap().clone();
        let latency = self.latency_ms;
        
        tokio::spawn(async move {
            // Simulate initial latency
            tokio::time::sleep(tokio::time::Duration::from_millis(latency)).await;
            
            let user_message = req.messages.last().map(|m| m.content.clone()).unwrap_or_default();
            let mock_resp = responses.iter()
                .find((prefix, _)|
user_message.starts_with(prefix.as_str()))
                .map(|(_, r)| r.clone())
                .unwrap_or_else(|| format!("Mock: {}", &user_message[..50]));
            
            // Simulate streaming chunks (word by word)
            for word in mock_resp.split_whitespace() {
                let chunk = StreamChunk {
                    content: format!("{} ", word),
                    finish_reason: None,
                    delta: Some(format!("{} ", word)),
                };
                
                if tx.send(Ok(chunk)).await.is_err() {
                    break; // Receiver dropped
                }
                
                tokio::time::sleep(tokio::time::Duration::from_millis(20)).await; // 20ms between chunks
            }
            
            // Send final chunk
            let _ = tx.send(Ok(StreamChunk {
                content: String::new(),
                finish_reason: Some("stop".to_string()),
                delta: None,
            })).await;
        });
        
        let stream = ReceiverStream::new(rx);
        Ok(Box::new(stream))
    }
}

/// Mock Tool Executor (logs calls but doesn't execute)
pub struct MockToolExecutor {
    calls: RwLock<Vec<ToolCall>>,
}

#[derive(Debug, Clone)]
pub struct ToolCall {
    pub name: String,
    pub arguments: serde_json::Value,
    pub timestamp: chrono::DateTime<chrono::Utc>,
}

impl MockToolExecutor {
    pub fn new() -> Self {
        Self { calls: RwLock::new(Vec::new()) }
    }
    
    pub fn get_calls(&self) -> Vec<ToolCall> {
        self.calls.read().unwrap().clone()
    }
    
    pub fn clear_calls(&self) {
        self.calls.write().unwrap().clear();
    }
}

#[async_trait]
impl ToolExecutor for MockToolExecutor {
    async fn execute_tool(&self, name: &str, args: serde_json::Value) -> Result<serde_json::Value> {
        // Log the call
        self.calls.write().unwrap().push(ToolCall {
            name: name.to_string(),
            arguments: args,
            timestamp: chrono::Utc::now(),
        });
        
        // Return mock result
        Ok(serde_json::json!({
            "status": "success",
            "output": format!("Mock execution of tool '{}'", name),
            "mock": true
        }))
    }
}

/// Mock Session Store (in-memory)
pub struct MockSessionStore {
    sessions: RwLock<HashMap<String, SessionData>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionData {
    pub id: String,
    pub user_id: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub messages: Vec<Message>,
    pub metadata: HashMap<String, String>,
}

impl MockSessionStore {
    pub fn new() -> Self {
        Self { sessions: RwLock::new(HashMap::new()) }
    }
    
    pub fn list_sessions(&self) -> Vec<SessionData> {
        self.sessions.read().unwrap().values().cloned().collect()
    }
}

#[async_trait]
impl SessionStore for MockSessionStore {
    async fn create_session(&self, user_id: &str, metadata: Option<HashMap<String, String>>) -> Result<String> {
        let id = format!("mock-session-{}", uuid::Uuid::new_v4());
        let session = SessionData {
            id: id.clone(),
            user_id: user_id.to_string(),
            created_at: chrono::Utc::now(),
            messages: vec![],
            metadata: metadata.unwrap_or_default(),
        };
        
        self.sessions.write().unwrap().insert(id.clone(), session);
        Ok(id)
    }
    
    async fn get_session(&self, session_id: &str) -> Result<Option<SessionData>> {
        Ok(self.sessions.read().unwrap().get(session_id).cloned())
    }
    
    // ... (implement other SessionStore methods)
}

/// Mock Event Bus (logs events but doesn't publish)
pub struct MockEventBus {
    events: RwLock<Vec<EventRecord>>,
}

#[derive(Debug, Clone)]
pub struct EventRecord {
    pub event_type: String,
    pub payload: serde_json::Value,
    pub timestamp: chrono::DateTime<chrono::Utc>,
}

impl MockEventBus {
    pub fn new() -> Self {
        Self { events: RwLock::new(Vec::new()) }
    }
    
    pub fn get_events(&self) -> Vec<EventRecord> {
        self.events.read().unwrap().clone()
    }
}

#[async_trait]
impl EventBus for MockEventBus {
    async fn publish(&self, event_type: &str, payload: serde_json::Value) -> Result<()> {
        self.events.write().unwrap().push(EventRecord {
            event_type: event_type.to_string(),
            payload,
            timestamp: chrono::Utc::now(),
        });
        Ok(())
    }
}
```

##### Task 3.3: 使用 Mock 编写 Server 集成测试

```rust
// crates/carpai-server/tests/integration_test.rs

use carpai_server::{
    mock_core::*,
    ServerCore,
    auth::jwt::JwtMiddleware,
};

#[tokio::test]
async fn test_chat_completion_with_mock_backend() {
    // Setup: Create mock backend
    let mock_inference = MockInferenceBackend::new();
    mock_inference.add_mock_response("hello", "Hello! I'm CarpAI server.");
    mock_inference.set_latency(30);  // Fast mock
    
    let mock_tools = MockToolExecutor::new();
    let mock_sessions = MockSessionStore::new();
    let mock_events = MockEventBus::new();
    
    // Build ServerCore with mocks
    let server = ServerCore::new(
        Arc::new(mock_inference),
        Arc::new(mock_tools),
        Arc::new(mock_sessions),
        Arc::new(mock_events),
    );
    
    // Execute: Call chat completion
    let request = CompletionRequest {
        session_id: "test-session-123".to_string(),
        messages: vec![
            Message { role: MessageRole::User, content: "hello".to_string(), name: None }
        ],
        max_tokens: Some(100),
        temperature: Some(0.7),
        stream: Some(false),
    };
    
    let response = server.complete(request).await.unwrap();
    
    // Verify: Check response
    assert_eq!(response.finish_reason, "stop");
    assert!(response.content.contains("CarpAI"));
    assert!(response.usage.total_tokens > 0);
    
    println!("✅ Integration test passed!");
    println!("   Response: {}", response.content);
}

#[tokio::test]
async fn test_streaming_with_mock() {
    let mock_inference = MockInferenceBackend::new();
    mock_inference.add_mock_response("stream", "This is a streaming test response with multiple words.");
    
    let server = ServerCore::new(
        Arc::new(mock_inference),
        Arc::new(MockToolExecutor::new()),
        Arc::new(MockSessionStore::new()),
        Arc::new(MockEventBus::new()),
    );
    
    let request = CompletionRequest {
        session_id: "test-stream".to_string(),
        messages: vec![
            Message { role: MessageRole::User, content: "stream".to_string(), name: None }
        ],
        stream: Some(true),
        ..Default::default()
    };
    
    let mut stream = server.stream_complete(request).await.unwrap();
    let mut chunks_received = 0;
    
    while let Some(chunk_result) = stream.next().await {
        let chunk = chunk_result.expect("Stream error");
        println!("   Chunk {}: {}", chunks_received, chunk.content);
        chunks_received += 1;
        
        if chunks_received > 10 {
            break; // Safety limit for tests
        }
    }
    
    assert!(chunks_received > 1, "Should receive multiple chunks");
    println!("✅ Streaming test passed! Received {} chunks", chunks_received);
}
```

**📝 Day 3 产出物**:
- [x] `src/core_bridge.rs` 接口契约定义
- [x] `src/mock_core.rs` 完整 Mock 实现 (~400行)
- [x] `tests/integration_test.rs` 集成测试用例
- [x] 所有 Mock 测试通过: `cargo test -p carpai-server -- --nocapture`

---

### **Phase 2: 等待期 (Day 4-7)** ⏸️ **保持活跃但非阻塞**

虽然等 Group A 完成 Batch 5，但你们可以做这些**高价值工作**:

#### **Day 4: 高级功能开发 (可选但推荐)**

**任务 4.1: WebSocket 支持 (实时通信)

```rust
// crates/carpai-server/src/ws/handler.rs

use axum::{
    extract::{ws::WebSocketUpgrade, State},
    response::Response,
};
use futures::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
) -> Response {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(mut socket: tokio_tungstenite::WebSocketStream<...>, state: AppState) {
    println!("🔌 Client connected via WebSocket");
    
    while let Some(msg) = socket.recv().await {
        match msg {
            Ok(Message::Text(text)) => {
                // Handle incoming message (chat, command, etc.)
                let response = process_ws_message(&text, &state).await;
                socket.send(Message::Text(response)).await.ok();
            }
            Ok(Message::Binary(data)) => {
                // Handle binary data (if needed)
            }
            Ok(Message::Close(_)) => {
                println!("🔌 Client disconnected");
                break;
            }
            Err(e) => {
                eprintln!("WS error: {:?}", e);
                break;
            }
            _ => {}
        }
    }
}
```

#### **Day 5-6: 企业级功能 (Enterprise Features)**

这些功能**完全不依赖 carpai-core**，可以提前做：

**任务 5.1: Multi-Tenancy (多租户)**

```rust
// crates/carpai-server/src/enterprise/multi_tenancy.rs

use std::sync::RwLock;
use std::collections::HashMap;

pub struct TenantManager {
    tenants: RwLock<HashMap<String, TenantConfig>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TenantConfig {
    pub id: String,
    pub name: String,
    pub plan: TenantPlan,  // "free" | "pro" | "enterprise"
    pub limits: ResourceLimits,
    pub settings: TenantSettings,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TenantPlan {
    Free,
    Pro,
    Enterprise,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceLimits {
    pub max_sessions: u32,
    pub max_agents: u32,
    pub max_api_calls_per_day: u64,
    pub max_storage_gb: u32,
}

impl TenantManager {
    pub fn new() -> Self {
        Self { tenants: RwLock::new(HashMap::new()) }
    }
    
    pub fn create_tenant(&self, config: TenantConfig) -> Result<()> {
        // Validate config
        if config.name.is_empty() {
            bail!("Tenant name cannot be empty");
        }
        
        self.tenants.write().unwrap().insert(config.id.clone(), config);
        Ok(())
    }
    
    pub fn get_tenant(&self, tenant_id: &str) -> Option<TenantConfig> {
        self.tenants.read().unwrap().get(tenant_id).cloned()
    }
    
    pub fn check_rate_limit(&self, tenant_id: &str) -> Result<bool> {
        let tenant = self.get_tenant(tenant_id)
            .ok_or_else(|| anyhow::anyhow!("Tenant not found"))?;
        
        // TODO: Implement actual rate limiting (Redis-based?)
        // For now, just return true
        Ok(true)
    }
}
```

**任务 5.2: Audit Log (审计日志)**

```rust
// crates/carpai-server/src/audit/log.rs

use serde::{Deserialize, Serialize};
use chrono::{DateTime, Utc};
use std::sync::Mutex;
use std::io::Write;
use std::fs::OpenOptions;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub id: String,
    pub timestamp: DateTime<Utc>,
    pub actor: String,         // user_id or "system"
    pub action: String,        // "session:create", "agent:execute"
    pub resource_type: String, // "session", "agent", "config"
    pub resource_id: String,
    pub details: serde_json::Value,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
}

pub struct AuditLogger {
    log_file: Mutex<std::fs::File>,
}

impl AuditLogger {
    pub fn new(log_path: &str) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)?;
        
        Ok(Self { log_file: Mutex::new(file) })
    }
    
    pub fn log_event(&self, event: AuditEvent) -> Result<()> {
        let line = serde_json::to_string(&event)?;
        let mut file = self.log_file.lock().unwrap();
        writeln!(file, "{}", line)?;
        Ok(())
    }
    
    /// Convenience methods for common actions
    pub fn log_session_created(&self, user_id: &str, session_id: &str) -> Result<()> {
        self.log_event(AuditEvent {
            id: format!("audit-{}", uuid::Uuid::new_v4()),
            timestamp: Utc::now(),
            actor: user_id.to_string(),
            action: "session:create".to_string(),
            resource_type: "session".to_string(),
            resource_id: session_id.to_string(),
            details: serde_json::json!({"action": "create"}),
            ip_address: None,
            user_agent: None,
        })
    }
    
    pub fn log_agent_executed(&self, user_id: &str, agent_id: &str, tool_name: &str) -> Result<()> {
        self.log_event(AuditEvent {
            id: format!("audit-{}", uuid::Uuid::new_v4()),
            timestamp: Utc::now(),
            actor: user_id.to_string(),
            action: "agent:execute_tool".to_string(),
            resource_type: "agent".to_string(),
            resource_id: agent_id.to_string(),
            details: serde_json::json!({"tool": tool_name}),
            ip_address: None,
            user_agent: None,
        })
    }
}
```

#### **Day 7: 最终准备 (等待 Group A 完成)**

**任务 7.1: 与 Group A 对接准备**

```markdown
## Group A/B Interface Handoff Checklist

在 Group A 完成 Batch 5 后，你们需要：

### ✅ 已完成 (Day 1-7):
- [ ] gRPC Proto 文件定义完毕
- [ ] REST API 路由骨架完成
- [ ] Auth/JWT/RBAC 框架完成
- [ ] Mock 核心模块完成并通过测试
- [ ] WebSocket 支持完成
- [ ] 多租户框架完成
- [ ] 审计日志系统完成

### ⏳ 待 Group A 提供 (Batch 5 完成后):
- [ ] `InferenceRouter` 实例化配置示例
- [ ] QwenLocalEngine 初始化参数
- [ ] Agent 运行时状态机文档
- [ ] Session 持久化格式说明
- [ ] Tool 注册表 schema

### 🔄 集成步骤 (Day 8 开始):
1. 替换 Mock 为真实的 `carpai-core` 实现
2. 运行全量集成测试
3. 性能基准测试
4. 安全扫描
```

---

### **Phase 3: 正式搬迁 (Day 8-10)** 🔴 **核心阶段**

#### **Day 8-9: Batch 6a (Server Core Module Migration)**

现在开始正式搬迁 src/ 中的 Server 模块！

#####搬迁列表 (来自 v4.1.1 §2.3):

| # | 源路径 | 目标路径 | 行数 | 复杂度 |
|---|--------|---------|------|--------|
| 1 | `src/server.rs` | `crates/carpai-server/src/server.rs` | ~450 | 🟡 |
| 2 | `src/api/` | `crates/carpai-server/src/api/` | ~337 | 🟡 |
| 3 | `src/grpc/` | `crates/carpai-server/src/grpc/` | **~947** | 🔴 **最高** |
| 4 | `src/rest/` | `crates/carpai-server/src/rest/` | ~450 | 🟡 |
| 5 | `src/ws/` | `crates/carpai-server/src/ws/` | ~150 | 🟢 |
| 6 | `src/auth/` | `crates/carpai-server/src/auth/` | **~800+** | 🔴 **高** |
| 7 | `src/security/` | `crates/carpai-server/src/security/` | ~200 | 🟡 |
| 8 | `src/bridge/` | `crates/carpai-server/src/bridge.rs` | ~300 | 🟡 |
| 9 | `src/protocol/` | `crates/carpai-server/src/protocol/` | ~250 | 🟡 |
| 10 | `src/transport/` | `crates/carpai-server/src/transport/` | ~200 | 🟡 |

**总计**: ~3,800+ 行代码, **预估 2 天**

##### 详细步骤:

###### Step 1: Pre-Batch6a Snapshot

```bash
./scripts/pre_batch_snapshot.sh batch6a
```

###### Step 2: 搬迁 grpc/ (最复杂!)

⚠️ **策略**: 因为 grpc/mod.rs 有 947 行，建议**拆分**:

```bash
# 原始文件
src/grpc/
├── mod.rs              # 947 行 (God module!)

# 目标结构 (拆分后)
crates/carpai-server/src/grpc/
├── mod.rs              # 重导出 + 服务注册 (~50 行)
├── services/
│   ├── health.rs      # HealthCheckService (~80 行)
│   ├── session.rs     # SessionService (~150 行)
│   ├── chat.rs         # ChatService (~200 行)
│   ├── agent.rs        # AgentService (~180 行)
│   └── tool.rs         # ToolService (~120 行)
├── utils/
│   ├── interceptors.rs # Auth/JWT interceptors (~100 行)
│   ├── error.rs        # Error conversion (~80 行)
│   └── metrics.rs      # Prometheus metrics (~60 行)
└── proto.rs             # Proto definitions (~77 行)
```

**迁移命令**:
```bash
# 1. 先创建新目录结构
mkdir -p crates/carpai-server/src/grpc/{services,utils}

# 2. 分析并拆分 src/grpc/mod.rs
# (手动操作: 将函数按服务分组到不同文件)

# 3. git mv 整个目录
git mv src/grpc crates/carpai-server/src/grpc

# 4. 更新内部 import 路径
# (所有 crate::grpc::xxx → super::services::xxx 或绝对路径)
```

###### Step 3: 搬迁 auth/ (第二复杂)

```bash
# auth/ 有 800+ 行且含多个子模块:
src/auth/
├── mod.rs              # 主入口
├── oauth/
│   ├── mod.rs          # OAuth 协调器
│   ├── github.rs       # GitHub OAuth
│   ├── google.rs       # Google OAuth
│   └── oidc.rs         # OpenID Connect
├── sso/
│   ├── mod.rs
│   ├── oidc.rs
│   └── saml.rs         # SAML 2.0 (企业级)
├── session.rs          # Session 管理
├── account_store.rs    # 用户账户存储
└── commands.rs         # 认证命令处理

# 搬迁命令
git mv src/auth crates/carpai-server/src/auth

# 注意: 你们在 Day 2 已经写了新的 auth 框架!
# 现在需要将旧代码合并进来或替换
```

**💡 建议**: 如果你们 Day 2 写的新 auth 框架更完善，可以考虑：
- 保留新框架作为主要实现
- 从旧 `src/auth/` 只提取**业务逻辑**（如 OAuth provider 配置）
- 删除旧的样板代码

###### Step 4: 搬迁其他模块 (较简单)

```bash
# Server 主逻辑
git mv src/server.rs crates/carpai-server/src/server.rs

# API 层
git mv src/api crates/carpai-server/src/api

# REST
git mv src/rest crates/carpai-server/src/rest

# WebSocket
git mv src/ws crates/carpai-server/src/ws

# 其他辅助模块
git mv src/security crates/carpai-server/src/security
git mv src/bridge.rs crates/carpai-server/src/bridge.rs
git mv src/protocol crates/carpai-server/src/protocol
git mv src/transport crates/carpai-server/src/transport
```

###### Step 5: 编译验证

```bash
# 1. 检查 carpai-server 编译
cargo check -p carpai-server

# 2. 如果有错误 (很可能!), 修复 import 路径
# 常见问题:
# - src/lib.rs 中的引用需要改为 carpai_server::
# - 内部模块间的相对路径需要调整

# 3. Clippy 检查
cargo clippy -p carpai-server

# 4. 测试
cargo test -p carpai-server

# 5. 手动验证 (重要!)
cargo run --package carpai-server  # 启动服务器
# 然后在另一个终端:
curl http://localhost:8080/health  # REST health check
grpcurl -plaintext localhost:50000 carpai.CarpAIService/HealthCheck  # gRPC
```

###### Step 6: Post-Batch6a Verification

```bash
./scripts/post_batch_verify.sh batch6a carpai-server
```

**验收标准**:
- [ ] `cargo check -p carpai-server`: **0 error**
- [ ] Server 可启动: `cargo run --package carpai-server` 无 panic
- [ ] gRPC Health Check 通过: `grpcurl -plaintext localhost:50000 list`
- [ ] REST Health Check 通过: `curl http://localhost:8080/health`
- [ ] Pre/Post Tag 已创建

---

#### **Day 10: Batch 6b (Enterprise Modules)**

##### 搬迁列表:

| # | 源路径 | 目标路径 | 行数 | 复杂度 |
|---|--------|---------|------|--------|
| 1 | `src/enterprise/` | `crates/carpai-server/src/enterprise/` | **~1000+** | 🔴 高 |
| 2 | `src/distributed/` | `crates/carpai-server/src/distributed/` | ~300 | 🟡 |
| 3 | `src/observability/` | `crates/carpai-server/src/observability/` | ~250 | 🟡 |
| 4 | `src/metrics.rs` | `crates/carpai-server/src/metrics.rs` | ~200 | 🟢 |
| 5 | `src/telemetry.rs` | `crates/carpai-server/src/telemetry.rs` | ~250 | 🟡 |
| 6 | `src/prometheus.rs` | `crates/carpai-server/src/prometheus.rs` | ~180 | 🟡 |
| 7 | `src/logging.rs` | `crates/carpai-server/src/logging.rs` | ~200 | 🟡 |
| 8 | `src/audit_log.rs` | `crates/carpai-server/src/audit_log.rs` | ~250 | 🟡 (你们已实现!) |
| 9 | `src/deny_log.rs` | `crates/carpai-server/src/deny_log.rs` | ~150 | 🟢 |

**总计**: ~2,800 行, **预估 1 天**

##### 关键点:

**Enterprise 模块** (`src/enterprise/`) 是最大的:
```bash
src/enterprise/
├── mod.rs                 # 入口 (~50 行)
├── auth.rs                # 企业认证 (RBAC扩展) (~150 行)
├── cache.rs               # 多租户缓存 (~100 行)
├── config.rs              # 企业配置 (~120 行)
├── db.rs                  # 数据库连接池 (~200 行)
├── discovery.rs           # 服务发现 (~150 行)
├── gdpr.rs                # GDPR 合规 (~180 行)
├── hipaa.rs               # HIPAA 医疗合规 (~200 行)
├── metrics.rs             # 企业指标 (~150 行)
├── priority.rs            # 优先级队列 (~100 行)
├── quota.rs               # 配额管理 (~180 行)
└── review.rs              # 审批流程 (~150 行)
```

**好消息**: 你们在 Day 5-6 已经实现了部分 enterprise 功能！
- ✅ Multi-Tenancy (TenantManager)
- ✅ Audit Logger
- 现在只需要把 `src/enterprise/` 的剩余部分搬过来并整合

##### 执行步骤 (简化版):

```bash
# 1. Pre-Batch6b snapshot
./scripts/pre_batch_snapshot.sh batch6b

# 2. 搬迁 enterprise (最大块)
git mv src/enterprise crates/carpai-server/src/enterprise

# 3. 搬迁其余小模块
git mv src/distributed crates/carpai-server/src/distributed
git mv src/observability crates/carpai-server/src/observability
git mv src/metrics.rs crates/carpai-server/src/metrics.rs
git mv src/telemetry.rs crates/carpai-server/src/telemetry.rs
git mv src/prometheus.rs crates/carpai-server/src/prometheus.rs
git mv src/logging.rs crates/carpai-server/src/logging.rs
# audit_log.rs 和 deny_log.rs 可能需要合并到已有的审计系统

# 4. 编译验证
cargo check -p carpai-server --features enterprise

# 5. Feature gate 测试
# 确保 enterprise 功能可以通过 feature flag 启用/禁用:
cargo check -p carpai-server  # without enterprise (should still work)
cargo check -p carpai-server --features enterprise  # with enterprise

# 6. Post verification
./scripts/post_batch_verify.sh batch6b carpai-server
```

---

## 📊 **Group B 完成标准 (Day 10 End)**

当满足以下条件时，Group B 任务完成:

### ✅ **必须项 (Must Have)**
- [ ] **Batch 6a 完成**:
  - [ ] `src/server.rs`, `api/`, `grpc/`, `rest/`, `ws/`, `auth/`, `security/` 全部搬迁
  - [ ] `cargo check -p carpai-server`: **0 error**
  - [ ] Server 可启动且 gRPC/REST health check 通过
  - [ ] Pre/Post Tag 已创建

- [ ] **Batch 6b 完成**:
  - [ ] `enterprise/`, `distributed/`, `observability/`, metrics 等全部搬迁
  - [ ] `cargo check -p carpai-server --features enterprise`: **0 error**
  - [ ] Feature gate 工作正常

### ✅ **推荐项 (Should Have)**
- [ ] 所有 Mock 测试替换为真实集成测试 (或保留 Mock 作为单元测试)
- [ ] 性能基准: gRPC latency < 100ms (local), REST < 50ms
- [ ] 安全扫描: 0 CRITICAL/HIGH CVE
- [ ] Docker 构建成功: `docker build -t carpai-server .`

### 📝 **文档产出**
- [ ] `docs/SERVER_DEPLOYMENT.md` (部署指南)
- [ ] `docs/API_REFERENCE.md` (API 文档 - 基于 proto 自动生成)
- [ ] `.migration-log/batch6a.log` 和 `batch6b.log` 完整填写

---

## 🎯 **Group B 关键里程碑提醒**

| 日期 | 里程碑 | 触发动作 |
|------|--------|---------|
| **Day 1 结束** | Proto + REST 骨架完成 | ✅ 可以开始写 API 文档 |
| **Day 2 结束** | Auth 框架完成 | ✅ JWT/RBAC 可测试 |
| **Day 3 结束** | Mock 系统完成 | ✅ 可以独立运行 Server (用Mock) |
| **Day 4-7** | 高级功能开发 | 🔄 保持活跃, 等 Group A |
| **Day 8 开始** | **Batch 6a 正式搬迁** | 🚨 必须与 Group A 同步 |
| **Day 9 结束** | Batch 6a 验证通过 | ✅ Server Core 就绪 |
| **Day 10 结束** | **Batch 6b + Phase 1 完成** | 🎉 准备进入 Phase 2 集成测试 |

---

## 💡 **Group B 专属技巧**

### 1️⃣ **如何处理 grpc/mod.rs (947行)?**

**方案 A: 拆分为多个 service 文件** (推荐)
```bash
# 使用 IDE 的 "Extract Method" 功能
# 或手动按 RPC 方法分组:
#   - HealthCheck → services/health.rs
#   - CreateSession/GetSession → services/session.rs
#   - Chat/Complete → services/chat.rs
#   - ExecuteTool → services/agent.rs
```

**方案 B: 保留大文件但改善结构**
```rust
// 如果拆分太耗时, 至少添加清晰的 section 注释:
mod grpc_services {
    // ==== Health Check ====
    async fn health_check(&self, ...) { ... }
    
    // ==== Session Management ====
    async fn create_session(&self, ...) { ... }
    
    // ==== Chat/Completion ====
    async fn chat(&self, ...) { ... }
    // ...
}
```

### 2️⃣ **如何处理 auth/ (OAuth/OIDC/SAML) 复杂依赖?**

**策略**: 分层解耦
```rust
// Layer 1: Auth trait (你们已定义)
pub trait AuthProvider: Send + Sync {
    async fn authenticate(&self, token: &str) -> Result<AuthUser>;
    async fn validate_permission(&self, user: &AuthUser, resource: &str, action: &str) -> bool;
}

// Layer 2: Concrete implementations (可插拔)
pub struct GithubAuthProvider { ... }
pub struct GoogleAuthProvider { ... }
pub struct OidcAuthProvider { ... }

// Layer 3: Factory (根据配置选择)
pub fn create_auth_provider(config: &AuthConfig) -> Box<dyn AuthProvider> {
    match config.provider.as_str() {
        "github" => Box::new(GithubAuthProvider::new(config.github)),
        "google" => Box::new(GoogleAuthProvider::new(config.google)),
        "oidc" => Box::new(OidcAuthProvider::new(config.oidc.unwrap())),
        _ => panic!("Unknown auth provider"),
    }
}
```

### 3️⃣ **如何与 Group A 协作?**

**每日同步机制**:
```markdown
## Group B Daily Standup Template (15 min)

### Progress (5 min)
- 昨天完成了什么?
- 今天计划做什么?
- 遇到什么阻塞?

### Dependencies on Group A (5 min)
- 我们需要哪些接口从 carpai-core 导出?
  - 例: InferenceRouter::new() 的参数是什么?
  - 例: Session 结构体的完整字段?
- 有没有我们可以先 Mock 掉的?

### Help Needed (5 min)
- Group A 有什么我们可以帮忙的?
  - 例: 帮忙 review他们的 InferenceRouter 设计?
  - 例: 协助定义 Session API?
```

---

## 🚀 **立即开始行动!**

### **现在就可以做的 3 件事**:

1. ✅ **创建 Pre-Batch6a Snapshot** (即使还没开始搬迁):
   ```bash
   ./scripts/pre_batch_snapshot.sh batch6a-prep
   ```

2. 📂 **打开这个手册**:
   ```
   docs/GROUP_B_SERVER_GUIDE.md  (本文件)
   ```

3. 🔨 **开始 Day 1 任务**:
   - 创建 `proto/carpai.proto` 文件
   - 设计 REST API 路由骨架
   - 搭建目录结构

---

## 📞 **需要帮助?**

如果在执行过程中遇到问题:

1. **查看日志**: `.migration-log/batch6*.log`
2. **回滚**: `git reset --hard pre-batch6a-*`
3. **联系 Group A Lead**: 讨论 InferenceRouter 接口细节
4. **联系我**: 提供 cargo check 错误输出

---

**祝 Group B 工作顺利! 🚀 你们是整个系统的"门面"，Server 端的质量直接决定用户体验!**

> **相关文档**:
> - [SERVER_ARCHITECTURE_V4.md](../SERVER_ARCHITECTURE_V4.md) (完整架构)
> - [BATCH1_EXECUTION_GUIDE.md](../docs/BATCH1_EXECUTION_GUIDE.md) (Group A 参考)
> - scripts/pre_batch_snapshot.sh (回滚工具)
> - scripts/post_batch_verify.sh (验证工具)
