//! CarpAI Client SDK
//!
//! Provides a consistent API for interacting with CarpAI services
//! across different IDEs and platforms.
//!
//! ## Features
//! - Unified API for IDE integration
//! - MCP client for connecting to MCP servers
//! - Response caching with LRU
//! - Retry logic with exponential backoff
//! - Config management
//! - OpenAI-compatible Chat Completions API
//! - Session CRUD operations

pub mod cache;
pub mod client;
pub mod config;
pub mod error;
pub mod ide;
pub mod mcp;
pub mod protocol;
pub mod session_api;
pub mod streaming;
pub mod types;

// WASM bindings (optional, for browser/VSCode webview)
#[cfg(feature = "wasm")]
pub mod wasm;

// Re-export most commonly used items
pub use cache::{CacheConfig, CacheManager};
pub use client::CarpAiClient;
pub use config::CarpAiConfig;
pub use error::CarpAiError;
pub use mcp::{
    HttpMcpClient, McpClient, McpClientError, McpClientManager, McpConnectionStatus,
    McpServerConfig, McpServerInfo, McpToolDefinition, McpTransport,
};
pub use types::*;

// Re-export Session API types
pub use session_api::{
    DeleteSessionResponse, GetMessagesRequest, GetMessagesResponse, MessageAppendRequest,
    SessionCreateRequest, SessionListRequest, SessionListResponse, SessionResponse,
};
