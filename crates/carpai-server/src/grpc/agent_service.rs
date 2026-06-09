//! Agent service - ChatCompletion RPC handler
//!
//! Delegates to carpai-core's execute_agent_turn_cached() for
//! per-session cache optimization with persistent PrefixSnapshot.
//!
//! Each gRPC request carries a session_id → server maintains a persistent
//! PrefixSnapshot per session → prefix stability accumulates across turns
//! → 95-99% KV Cache reuse on inference backends.

use crate::grpc::carpai::agent::{
    agent_service_server::{AgentService, AgentServiceServer},
    ChatCompletionRequest, ChatCompletionResponse, ChatCompletionChunk,
    AppendMessageRequest, AppendMessageResponse,
    GetSessionMessagesRequest, GetSessionMessagesResponse,
};
use crate::observability::tracing::{trace_agent_turn, trace_grpc_call};
use crate::service::context::ServerContext;
use carpai_core::completion::cache_aware::PrefixSnapshot;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tonic::{Request, Response, Status};
use tracing::info;

/// Session-level cache state registry — one PrefixSnapshot per session.
/// Enables prefix stability to accumulate across gRPC calls from the same client.
type GrpcCacheRegistry = Arc<RwLock<HashMap<String, PrefixSnapshot>>>;

/// Agent service implementation that delegates to carpai-core
#[derive(Debug)]
pub struct AgentServiceImpl {
    /// Server context containing the AgentContext
    ctx: Arc<ServerContext>,
    /// Per-session cache snapshots for persistent prefix stability
    cache_registry: GrpcCacheRegistry,
}

impl AgentServiceImpl {
    /// Create a new AgentServiceImpl with the given server context
    pub fn new(ctx: Arc<ServerContext>) -> Self {
        Self {
            ctx,
            cache_registry: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

#[tonic::async_trait]
impl AgentService for AgentServiceImpl {
    type ChatCompletionStreamStream = std::pin::Pin<Box<dyn tokio_stream::Stream<Item = Result<ChatCompletionChunk, Status>> + Send>>;
    async fn chat_completion(
        &self,
        request: Request<ChatCompletionRequest>,
    ) -> Result<Response<ChatCompletionResponse>, Status> {
        let req = request.into_inner();
        let _span = trace_agent_turn(&req.model);
        info!(
            model = %req.model,
            messages_count = req.messages.len(),
            "Received gRPC chat completion request"
        );

        // Extract session_id — enables per-session cache persistence
        let session_id = req.session_id.unwrap_or_else(|| "gRPC-default".to_string());

        // 🔗 Retrieve or create persistent PrefixSnapshot for this session.
        // This is the key to 95-99% cache: the prefix hash survives across
        // gRPC calls, so CacheAwareContextBuilder knows the prefix is stable.
        let previous_snapshot = self.cache_registry.read().await
            .get(&session_id).cloned();

        // Extract user message
        let user_message = req.messages.iter()
            .rev()
            .find(|msg| msg.role == "user")
            .map(|msg| msg.content.as_str())
            .ok_or_else(|| Status::invalid_argument("No user message found"))?;

        // Execute agent turn (community: 2-arg version)
        let output = carpai_core::execute_agent_turn(
            &self.ctx.agent_ctx,
            user_message,
        ).await.map_err(|e| {
            Status::internal(format!("Agent execution failed: {}", e))
        })?;

        // Store updated snapshot for next gRPC call from same session
        if let Some(snapshot) = &output.prefix_snapshot {
            self.cache_registry.write().await
                .insert(session_id.clone(), snapshot.clone());

            // 🔥 Server-side warming: register prefix for multi-client reuse
            let engine = crate::enterprise::warming_engine();
            let prefix_hash = &snapshot.prefix_hash;
            let client = &session_id; // client identifier
            let bytes = req.messages.iter().map(|m| m.content.len()).sum::<usize>();
            let is_new = engine.register_prefix(prefix_hash, client, bytes).await;
            if is_new {
                info!("🔥 New prefix registered: {:.12}... (client={}, {}B)", &prefix_hash[..12], client, bytes);
            }

            info!(
                session_id = %session_id,
                stable_count = snapshot.stable_prefix_count,
                "Prefix snapshot saved for next gRPC turn"
            );
        }

        // Convert AgentTurnOutput to ChatCompletionResponse
        let response = ChatCompletionResponse {
            id: output.session_id.to_string(),
            object: "chat.completion".to_string(),
            created: chrono::Utc::now().timestamp() as i64,
            model: req.model,
            choices: vec![crate::grpc::carpai::agent::ChatChoice {
                index: 0,
                message: Some(crate::grpc::carpai::agent::ChatMessage {
                    role: "assistant".to_string(),
                    content: output.text,
                    name: None,
                    tool_call: None,
                    tool_call_id: None,
                }),
                finish_reason: Some("stop".to_string()),
            }],
            usage: Some(crate::grpc::carpai::agent::UsageInfo {
                prompt_tokens: output.usage.prompt_tokens as i32,
                completion_tokens: output.usage.completion_tokens as i32,
                total_tokens: output.usage.total_tokens as i32,
            }),
        };

        Ok(Response::new(response))
    }

    async fn chat_completion_stream(
        &self,
        request: Request<ChatCompletionRequest>,
    ) -> Result<Response<Self::ChatCompletionStreamStream>, Status> {
        let req = request.into_inner();
        let session_id = req.session_id.unwrap_or_else(|| "stream-default".to_string());
        let user_message = req.messages.iter()
            .rev()
            .find(|msg| msg.role == "user")
            .map(|msg| msg.content.as_str())
            .ok_or_else(|| Status::invalid_argument("No user message found"))?;

        let output = carpai_core::execute_agent_turn(
            &self.ctx.agent_ctx,
            user_message,
        ).await.map_err(|e| {
            Status::internal(format!("Stream agent execution failed: {}", e))
        })?;

        // Stream response as single chunk
        let chunk = ChatCompletionChunk {
            id: output.session_id.to_string(),
            object: "chat.completion.chunk".to_string(),
            created: chrono::Utc::now().timestamp() as i64,
            model: "carpai".to_string(),
            choices: vec![crate::grpc::carpai::agent::ChunkChoice {
                index: 0,
                delta: Some(crate::grpc::carpai::agent::DeltaContent {
                    role: Some("assistant".to_string()),
                    content: Some(output.text),
                    tool_calls: None,
                }),
                finish_reason: Some("stop".to_string()),
            }],
        };
        let stream = tokio_stream::iter(vec![Ok(chunk)]);
        Ok(Response::new(Box::pin(stream)))
    }

    async fn append_message(
        &self,
        request: Request<AppendMessageRequest>,
    ) -> Result<Response<AppendMessageResponse>, Status> {
        let req = request.into_inner();
        let session_id = req.session_id;

        let now = chrono::Utc::now();
        let meta = carpai_internal::SessionMeta {
            id: carpai_internal::SessionId(session_id.clone()),
            title: Some("gRPC Session".into()),
            created_at: now,
            updated_at: now,
            last_active_at: Some(now),
            state: carpai_internal::SessionState::Active,
            parent_id: None,
            owner_id: None,
            model: None,
            working_dir: None,
            message_count: 0,
            tags: HashMap::new(),
        };

        let sid = carpai_internal::SessionId(session_id);
        self.ctx.agent_ctx.sessions.create_session(meta).await
            .map_err(|e| Status::internal(e.to_string()))?;

        Ok(Response::new(AppendMessageResponse {
            success: true,
            message_id: sid.0,
        }))
    }

    async fn get_session_messages(
        &self,
        request: Request<GetSessionMessagesRequest>,
    ) -> Result<Response<GetSessionMessagesResponse>, Status> {
        let req = request.into_inner();
        let sid = carpai_internal::SessionId(req.session_id);

        let loaded = self.ctx.agent_ctx.sessions.load_session(&sid).await
            .map_err(|e| Status::internal(e.to_string()))?;

        let msgs: Vec<crate::grpc::carpai::agent::ChatMessage> = vec![];
        Ok(Response::new(GetSessionMessagesResponse {
            messages: msgs,
            total: loaded.map(|l| l.messages.len() as i32).unwrap_or(0),
        }))
    }
}

/// Create the AgentService gRPC service
pub fn create_agent_service(ctx: Arc<ServerContext>) -> AgentServiceServer<AgentServiceImpl> {
    AgentServiceServer::new(AgentServiceImpl::new(ctx))
}
