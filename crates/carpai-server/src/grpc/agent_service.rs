//! Agent service - ChatCompletion RPC handler
//!
//! Delegates to carpai-core's execute_agent_turn_with_session() for
//! per-session cache optimization (85-92% KV Cache reuse).
//!
//! Each gRPC request carries a session_id → server maintains a persistent
//! CacheAwareContextBuilder per session → prefix remains byte-identical
//! across turns → high cache hit rates on ALL inference backends.

use crate::grpc::carpai::agent::{
    agent_service_server::{AgentService, AgentServiceServer},
    ChatCompletionRequest, ChatCompletionResponse, ChatCompletionChunk,
    AppendMessageRequest, AppendMessageResponse,
    GetSessionMessagesRequest, GetSessionMessagesResponse,
};
use crate::service::context::ServerContext;
use tonic::{Request, Response, Status, Streaming};
use tracing::info;
use std::sync::Arc;

/// Agent service implementation that delegates to carpai-core
#[derive(Debug)]
pub struct AgentServiceImpl {
    /// Server context containing the AgentContext
    ctx: Arc<ServerContext>,
}

impl AgentServiceImpl {
    /// Create a new AgentServiceImpl with the given server context
    pub fn new(ctx: Arc<ServerContext>) -> Self {
        Self { ctx }
    }
}

#[tonic::async_trait]
impl AgentService for AgentServiceImpl {
    async fn chat_completion(
        &self,
        request: Request<ChatCompletionRequest>,
    ) -> Result<Response<ChatCompletionResponse>, Status> {
        let req = request.into_inner();
        info!(
            model = %req.model,
            messages_count = req.messages.len(),
            "Received chat completion request"
        );

        // Extract session_id from request — enables per-session cache optimization
        let session_id = req.session_id.unwrap_or_else(|| "gRPC-default".to_string());

        // Extract user message
        let user_message = req.messages.iter()
            .rev()
            .find(|msg| msg.role == "user")
            .map(|msg| msg.content.as_str())
            .ok_or_else(|| Status::invalid_argument("No user message found"))?;

        // Execute agent turn with session-aware cache optimization
        // Same session_id → same CacheAwareContextBuilder → prefix stable → high cache hits
        let output = carpai_core::execute_agent_turn_with_session(
            &self.ctx.agent_ctx,
            user_message,
            &session_id,
        ).await.map_err(|e| {
            Status::internal(format!("Agent execution failed: {}", e))
        })?;

        // Convert AgentTurnOutput to ChatCompletionResponse
        let response = ChatCompletionResponse {
            id: output.session_id.to_string(),
            object: "chat.completion".to_string(),
            created: chrono::Utc::now().timestamp() as i64,
            model: req.model,
            choices: vec![carpai::agent::ChatChoice {
                index: 0,
                message: Some(carpai::agent::ChatMessage {
                    role: "assistant".to_string(),
                    content: output.text,
                    name: None,
                }),
                finish_reason: "stop".to_string(),
            }],
            usage: Some(carpai::agent::UsageInfo {
                prompt_tokens: output.usage.prompt_tokens as i32,
                completion_tokens: output.usage.completion_tokens as i32,
                total_tokens: output.usage.total_tokens as i32,
            }),
        };

        Ok(Response::new(response))
    }

    type ChatCompletionStreamStream =
        std::pin::Pin<Box<dyn tokio_stream::Stream<Item = Result<ChatCompletionChunk, Status>> + Send + 'static>>;

    async fn chat_completion_stream(
        &self,
        request: Request<ChatCompletionRequest>,
    ) -> Result<Response<Self::ChatCompletionStreamStream>, Status> {
        let req = request.into_inner();
        info!(
            model = %req.model,
            "Received streaming chat completion request"
        );

        // TODO: Implement proper streaming in Week 7-8
        // For now, return a single chunk with the response
        let user_message = req.messages.iter()
            .rev()
            .find(|msg| msg.role == "user")
            .map(|msg| msg.content.as_str())
            .ok_or_else(|| Status::invalid_argument("No user message found"))?;

        let output = carpai_core::execute_agent_turn(
            &self.ctx.agent_ctx,
            user_message,
        ).await.map_err(|e| {
            Status::internal(format!("Agent execution failed: {}", e))
        })?;

        let chunk = ChatCompletionChunk {
            id: output.session_id.to_string(),
            object: "chat.completion.chunk".to_string(),
            created: chrono::Utc::now().timestamp() as i64,
            model: req.model,
            choices: vec![carpai::agent::ChatChoiceChunk {
                index: 0,
                delta: Some(carpai::agent::ChatMessage {
                    role: "assistant".to_string(),
                    content: output.text,
                    name: None,
                }),
                finish_reason: Some("stop".to_string()),
            }],
        };

        let stream = tokio_stream::once(Ok(chunk));
        Ok(Response::new(Box::pin(stream)))
    }

    async fn append_message(
        &self,
        request: Request<AppendMessageRequest>,
    ) -> Result<Response<AppendMessageResponse>, Status> {
        let req = request.into_inner();
        info!(
            session_id = %req.session_id,
            "Received append message request"
        );

        // Use SessionStore from AgentContext to append message
        use carpai_internal::{SessionStore, SessionId, StoredMessage, MessageRole, ContentBlock};

        let session_id = SessionId(req.session_id);
<<<<<<< Updated upstream
        let role_str = req.message.as_ref().map(|m| m.role.as_str()).unwrap_or("user");
        let content_str = req.message.as_ref().map(|m| m.content.as_str()).unwrap_or_default();
        let message = StoredMessage {
            id: uuid::Uuid::new_v4().to_string(),
            role: match role_str {
=======
        let message = StoredMessage {
            id: uuid::Uuid::new_v4().to_string(),
            role: match req.role.as_str() {
>>>>>>> Stashed changes
                "user" => MessageRole::User,
                "assistant" => MessageRole::Assistant,
                "system" => MessageRole::System,
                _ => MessageRole::User,
            },
<<<<<<< Updated upstream
            content: vec![ContentBlock::Text { text: content_str.to_string() }],
=======
            content: vec![ContentBlock::Text { text: req.content }],
>>>>>>> Stashed changes
            timestamp: chrono::Utc::now(),
            token_usage: None,
            model: None,
        };

        self.ctx.agent_ctx.sessions.append_messages(session_id, vec![message])
            .await
            .map_err(|e| Status::internal(format!("Failed to append message: {}", e)))?;

        Ok(Response::new(AppendMessageResponse {
            success: true,
        }))
    }

    async fn get_session_messages(
        &self,
        request: Request<GetSessionMessagesRequest>,
    ) -> Result<Response<GetSessionMessagesResponse>, Status> {
        let req = request.into_inner();
        info!(session_id = %req.session_id, "Received get session messages request");

        // Use SessionStore from AgentContext to load session
        use carpai_internal::{SessionStore, SessionId};

        let session_id = SessionId(req.session_id);
<<<<<<< Updated upstream
        let session: Box<dyn carpai_internal::Session> = self.ctx.agent_ctx.sessions.load_session(&session_id)
=======
        let session = self.ctx.agent_ctx.sessions.load_session(&session_id)
>>>>>>> Stashed changes
            .await
            .map_err(|e| Status::internal(format!("Failed to load session: {}", e)))?
            .ok_or_else(|| Status::not_found("Session not found"))?;

        let messages = session.messages.iter().map(|msg| {
            let content = if msg.content.is_empty() {
                String::new()
            } else {
                match &msg.content[0] {
                    carpai_internal::ContentBlock::Text { text } => text.clone(),
                    carpai_internal::ContentBlock::ToolUse { name, input, .. } => {
                        format!("[Tool Call] {}({})", name, input)
                    }
                    carpai_internal::ContentBlock::ToolResult { content, .. } => content.clone(),
                    carpai_internal::ContentBlock::Thinking { text, .. } => text.clone(),
                }
            };

<<<<<<< Updated upstream
            ChatMessage {
=======
            carpai::agent::ChatMessage {
>>>>>>> Stashed changes
                role: match msg.role {
                    carpai_internal::MessageRole::User => "user".to_string(),
                    carpai_internal::MessageRole::Assistant => "assistant".to_string(),
                    carpai_internal::MessageRole::System => "system".to_string(),
                    carpai_internal::MessageRole::Tool => "tool".to_string(),
                },
                content,
                name: None,
<<<<<<< Updated upstream
                tool_call: None,
                tool_call_id: None,
=======
>>>>>>> Stashed changes
            }
        }).collect();

        Ok(Response::new(GetSessionMessagesResponse {
            messages,
<<<<<<< Updated upstream
            total: messages.len() as i32,
=======
            session_id: req.session_id,
>>>>>>> Stashed changes
        }))
    }
}

pub fn create_agent_service(ctx: Arc<ServerContext>) -> AgentServiceServer<AgentServiceImpl> {
    AgentServiceServer::new(AgentServiceImpl::new(ctx))
}
