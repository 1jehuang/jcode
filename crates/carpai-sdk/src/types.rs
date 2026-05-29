//! Common types used across CarpAI SDK

use crate::error::{CarpAiError, Result};
use serde::{Deserialize, Serialize};

/// Request ID wrapper
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RequestId(pub String);

impl RequestId {
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }
}

impl Default for RequestId {
    fn default() -> Self {
        Self::new()
    }
}

/// Session ID for conversation continuity
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionId(pub String);

impl SessionId {
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

/// Completion request
///
/// # Examples
///
/// ```
/// use carpai_sdk::CompletionRequest;
///
/// // Simple completion
/// let request = CompletionRequest {
///     prompt: "Explain Rust ownership".to_string(),
///     max_tokens: Some(200),
///     temperature: Some(0.7),
///     ..Default::default()
/// };
///
/// // With context
/// use carpai_sdk::CompletionContext;
/// let request_with_context = CompletionRequest {
///     prompt: "Complete this function".to_string(),
///     context: CompletionContext {
///         file_path: Some("src/main.rs".to_string()),
///         language: Some("rust".to_string()),
///         surrounding_code: Some("fn main() {".to_string()),
///         ..Default::default()
///     },
///     ..Default::default()
/// };
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionRequest {
    /// The prompt text
    pub prompt: String,

    /// Optional session ID for conversation continuity
    pub session_id: Option<SessionId>,

    /// Model to use (e.g., "gpt-4", "claude-3")
    pub model: Option<String>,

    /// Maximum tokens to generate
    pub max_tokens: Option<u32>,

    /// Temperature for randomness (0.0 - 2.0)
    pub temperature: Option<f64>,

    /// Stop sequences
    #[serde(default)]
    pub stop_sequences: Vec<String>,

    /// Top-p sampling parameter
    pub top_p: Option<f64>,

    /// Additional context or metadata
    #[serde(default)]
    pub context: CompletionContext,
}

/// Additional context for completion requests
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CompletionContext {
    /// File path if completing code in a file
    pub file_path: Option<String>,

    /// Language of the code being written
    pub language: Option<String>,

    /// Cursor position (line, column)
    pub cursor_position: Option<(u32, u32)>,

    /// Surrounding code context
    pub surrounding_code: Option<String>,

    /// Project root path
    pub project_root: Option<String>,

    /// Custom metadata
    #[serde(default)]
    pub metadata: std::collections::HashMap<String, String>,
}

impl CompletionRequest {
    /// Validate request parameters
    pub fn validate(&self) -> Result<()> {
        // Prompt length limit (100K characters)
        if self.prompt.len() > 100_000 {
            return Err(CarpAiError::Validation {
                message: "Prompt exceeds maximum length of 100,000 characters".to_string(),
                field: Some("prompt".to_string()),
                suggestion: Some(
                    "Consider splitting into smaller chunks or using file context".to_string(),
                ),
            });
        }

        // Temperature range check (0.0 - 2.0)
        if let Some(temp) = self.temperature {
            if !(0.0..=2.0).contains(&temp) {
                return Err(CarpAiError::Validation {
                    message: format!("Temperature {} out of range [0.0, 2.0]", temp),
                    field: Some("temperature".to_string()),
                    suggestion: Some("Use a value between 0.0 and 2.0".to_string()),
                });
            }
        }

        // Max tokens sanity check
        if let Some(tokens) = self.max_tokens {
            if tokens == 0 || tokens > 100_000 {
                return Err(CarpAiError::Validation {
                    message: format!("Max tokens {} is unreasonable", tokens),
                    field: Some("max_tokens".to_string()),
                    suggestion: Some("Use a value between 1 and 100,000".to_string()),
                });
            }
        }

        // Top-p range check (0.0 - 1.0)
        if let Some(top_p) = self.top_p {
            if !(0.0..=1.0).contains(&top_p) {
                return Err(CarpAiError::Validation {
                    message: format!("Top-p {} out of range [0.0, 1.0]", top_p),
                    field: Some("top_p".to_string()),
                    suggestion: Some("Use a value between 0.0 and 1.0".to_string()),
                });
            }
        }

        Ok(())
    }
}

/// Completion response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionResponse {
    /// Generated text
    pub text: String,

    /// Request ID
    pub request_id: RequestId,

    /// Session ID (for continuing conversation)
    pub session_id: Option<SessionId>,

    /// Model that generated the response
    pub model: String,

    /// Token usage information
    pub usage: TokenUsage,

    /// Latency in milliseconds
    pub latency_ms: f64,

    /// Whether the response was cached
    #[serde(default)]
    pub cached: bool,

    /// Finish reason (stop, length, etc.)
    pub finish_reason: Option<String>,
}

/// Token usage information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenUsage {
    /// Number of prompt tokens
    pub prompt_tokens: u32,

    /// Number of completion tokens
    pub completion_tokens: u32,

    /// Total tokens used
    pub total_tokens: u32,
}

/// Chat message role
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
}

/// Chat message
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: MessageRole,
    pub content: String,
}

/// Chat completion request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatCompletionRequest {
    /// Messages in the conversation
    pub messages: Vec<ChatMessage>,

    /// Model to use
    pub model: Option<String>,

    /// Maximum tokens to generate
    pub max_tokens: Option<u32>,

    /// Temperature
    pub temperature: Option<f64>,

    /// Additional parameters
    #[serde(default)]
    pub params: GenerationParams,
}

/// Generation parameters
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GenerationParams {
    pub temperature: Option<f64>,
    pub max_tokens: Option<u32>,
    pub top_p: Option<f64>,
    pub frequency_penalty: Option<f64>,
    pub presence_penalty: Option<f64>,
    pub stop_sequences: Vec<String>,
}

/// Chat completion response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatCompletionResponse {
    /// The assistant's message
    pub message: ChatMessage,

    /// Request ID
    pub request_id: RequestId,

    /// Model used
    pub model: String,

    /// Token usage
    pub usage: TokenUsage,

    /// Latency
    pub latency_ms: f64,

    /// Cached flag
    #[serde(default)]
    pub cached: bool,
}

/// Streaming chunk
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamChunk {
    /// Content delta (partial text)
    pub content: Option<String>,

    /// Chunk index
    pub index: usize,

    /// Is this the final chunk?
    #[serde(default)]
    pub is_final: bool,

    /// Finish reason (only present in final chunk)
    pub finish_reason: Option<String>,

    /// Usage information (only present in final chunk)
    pub usage: Option<TokenUsage>,
}

/// Code action type
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CodeActionType {
    Explain,
    Refactor,
    FixBug,
    GenerateTests,
    Optimize,
    Document,
    Custom(String),
}

/// Code action request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeActionRequest {
    /// Action type
    pub action_type: CodeActionType,

    /// Code to act on
    pub code: String,

    /// File path
    pub file_path: Option<String>,

    /// Language
    pub language: Option<String>,

    /// Selection range (start_line, start_col, end_line, end_col)
    pub selection: Option<(u32, u32, u32, u32)>,

    /// Additional instructions
    pub instruction: Option<String>,
}

/// Code action response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeActionResponse {
    /// Result text (explanation, refactored code, etc.)
    pub result: String,

    /// Modified code (if applicable)
    pub modified_code: Option<String>,

    /// Confidence score (0.0 - 1.0)
    pub confidence: f64,

    /// Request ID
    pub request_id: RequestId,
}

/// Health check response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthCheckResponse {
    /// Service status
    pub status: HealthStatus,

    /// Server version
    pub version: Option<String>,

    /// Uptime in seconds
    pub uptime_secs: Option<u64>,

    /// Additional details
    #[serde(default)]
    pub details: std::collections::HashMap<String, String>,
}

/// Health status enum
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HealthStatus {
    Healthy,
    Degraded,
    Unhealthy,
}
