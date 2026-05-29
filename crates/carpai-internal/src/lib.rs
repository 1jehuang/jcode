//! # CarpAI Internal API Layer
//!
//! This crate defines the internal trait interfaces that decouple:
//! - Agent runtime from concrete completion/inference engines
//! - TUI from direct provider dependencies
//! - Enterprise features from core logic
//! - CLI mode from Server mode
//!
//! ## Architecture (Phase 1 — Trait Layer)
//!
//! ```
//! IDE Plugin ──gRPC──> CarpAI Server ──REST/WS──> Web UI
//!                               │
//!                          Internal API (trait objects)
//!                               │
//!                     ┌─────────┼──────────────────┐
//!                     ▼         ▼                  ▼
//!               SessionStore  ToolExecutor    InferenceBackend
//!               VirtualFS     EventBus        MemoryBackend
//!               CodeCompletion AuthProvider
//!                                          AgentContext (assembly)
//! ```
//!
//! ## Module Map
//!
//! | Module | Trait | Purpose |
//! |--------|-------|---------|
//! | `completion` | `CodeCompletion` | Inline/chat code completion |
//! | `auth` | `AuthProvider` | JWT/API-key auth + RBAC |
//! | `inference` | `InferenceEngine` | Base LLM inference |
//! | `inference_backend` | `InferenceBackend` | Enhanced: routing, quota, fallback |
//! | `memory` | `MemoryStore` | Base memory persistence |
//! | `memory_backend` | `MemoryBackend` | Enhanced: vector search, dedup, tiers |
//! | `tools` | `ToolRegistry` | Tool discovery (existing) |
//! | `tool_executor` | `ToolExecutor` | Tool execution with sandboxing + audit |
//! | `session` | `SessionStore` | Session CRUD + message append + state machine |
//! | `filesystem` | `VirtualFileSystem` | File ops with path sandboxing + audit |
//! | `event_bus` | `EventBus` | Pub/sub event system (in-process / Redis / Kafka) |
//! | `agent_context` | `AgentContext` | Central DI container assembling all traits |

// --- Base Traits (pre-existing) ---
pub mod auth;
pub mod completion;
pub mod inference;
pub mod memory;
pub mod tools;

// --- Phase 1 New Traits ---
pub mod agent_context;
pub mod event_bus;
pub mod filesystem;
pub mod inference_backend;
pub mod memory_backend;
pub mod session;
pub mod tool_executor;

// ========================================================================
// Re-exports — Public API surface
// ========================================================================

// --- Base traits (backward compatible) ---
pub use auth::{
    ApiKeyValidator, AuthError, AuthProvider, AuthToken, Permission, UserInfo, UserTier,
};
pub use completion::{CodeCompletion, CompletionCandidate, CompletionRequest};
pub use inference::{
    HealthStatus, InferenceEngine, InferenceRequest, InferenceResponse, ModelInfo, TokenUsage,
};
pub use memory::{MemoryEntry, MemoryError, MemoryQuery, MemoryStore, MemoryType};
pub use tools::{ToolDefinition, ToolExecution, ToolRegistry};

// --- Phase 1 new traits ---
pub use event_bus::{
    AgentTurnCompleted,
    AgentTurnStarted,
    BusEvent,
    BusEventEnvelope,
    BusHealth,
    BusSubscriber,
    EventBus,
    EventBusError,
    FileModified,
    FileOperationType,
    InferenceCompleted,
    // Built-in events
    SessionCreated,
    SessionMessagesAppended,
    SessionStateChanged,
    SystemHealthChanged,
    SystemStatus,
    ToolExecuted,
};
pub use filesystem::{
    ContentMatch, FileEntry, FileMeta, FileWriteResult, FsError, FsEvent, SearchOptions,
    SearchResult, VirtualFileSystem,
};
pub use inference_backend::{
    ChatCompletionRequest,
    ChatCompletionResponse,
    ChatContent,
    ChatMessage,
    ChatRole,
    Choice,
    CompletionTokenUsage,
    FallbackInfo,
    // Fallback types
    FallbackReason,
    InferenceBackend,
    InferenceUserTier,
    // Response types
    LogProbs,
    ModelSelectionConstraints,
    QuotaUsage,
    RoutedModelInfo,
    StreamChunk,
    // Streaming types
    StreamChunkType,
    TokenLogProb,
    TopLogProb,
};
pub use memory_backend::{
    CleanupOptions, CleanupResult, EnhancedMemoryEntry, EnhancedMemoryQuery, EnhancedMemoryStats,
    EnhancedMemoryUpdate, MemoryBackend, MemoryScope, Reinforcement, TrustLevel,
    VectorSearchOptions, VectorSearchResult,
};
pub use session::{
    CompactionSnapshot, ContentBlock, LoadedSession, MessageRole, SessionError, SessionFilter,
    SessionId, SessionMeta, SessionMetaUpdate, SessionState, SessionStore, StoredMessage,
};
pub use tool_executor::{
    ExecutionMode, ToolCategory, ToolContext, ToolExecError, ToolExecutionRecord, ToolExecutor,
    ToolRequest, ToolResponse, ToolSchema, ValidationResult,
};

// --- Assembly ---
pub use agent_context::{AgentContext, AgentContextBuilder, AppConfig, AppMode, RequestMetadata};
