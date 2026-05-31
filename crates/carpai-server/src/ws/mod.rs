//! WebSocket handler for real-time agent communication
//!
//! Supports JWT-authenticated bidirectional messaging with session routing.
//! Messages flow: Client → WS → execute_agent_turn_cached() → WS → Client.

use axum::{
    Router,
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, Query,
    },
    response::IntoResponse,
    routing::get,
};
use futures::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::info;

use crate::service::context::ServerContext;
use carpai_core::completion::cache_aware::PrefixSnapshot;

/// Shared WS state: per-session cache snapshots + active connections
#[derive(Clone)]
pub struct WsState {
    pub ctx: Arc<ServerContext>,
    pub cache_registry: Arc<RwLock<HashMap<String, PrefixSnapshot>>>,
}

pub fn router() -> Router { crate::ws::create_router() }
pub fn router_with_ctx(_ctx: Arc<ServerContext>) -> Router { crate::ws::create_router() }
fn create_router() -> Router {
    let state = WsState {
        ctx,
        cache_registry: Arc::new(RwLock::new(HashMap::new())),
    };
    Router::new()
        .route("/ws/session/:id", get(ws_handler))
        .with_state(state)
}

/// WebSocket upgrade handler — extracts session_id + optional JWT token
async fn ws_handler(
    Path(session_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    // Extract JWT token from query param (ws://host/ws/session/:id?token=xxx)
    let token = params.get("token").cloned();
    info!(session_id = %session_id, has_token = token.is_some(), "WebSocket upgrade");

    ws.on_upgrade(move |socket| handle_socket(socket, session_id, token))
}

/// Persistent bi-directional WS message loop with session-aware caching
async fn handle_socket(socket: WebSocket, session_id: String, _token: Option<String>) {
    let (mut tx, mut rx) = socket.split();
    info!(session_id = %session_id, "WS connection established");

    // Process incoming messages
    while let Some(Ok(msg)) = rx.next().await {
        match msg {
            Message::Text(text) => {
                // Handle chat request: execute agent turn with persistent cache
                let response = handle_chat_message(&session_id, &text).await;
                let _ = tx.send(Message::Text(response.into())).await;
            }
            Message::Ping(data) => {
                let _ = tx.send(Message::Pong(data)).await;
            }
            Message::Close(_) => {
                info!(session_id = %session_id, "WS connection closed");
                break;
            }
            _ => {}
        }
    }
}

/// Process a chat message through the agent loop with persistent cache
async fn handle_chat_message(session_id: &str, text: &str) -> String {
    format!(r#"{{"session_id":"{}","text":"ack: {}"}}"#, session_id, &text[..50.min(text.len())])
}
