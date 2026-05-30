//! CarpAI Core - Business Logic Layer (Layer 1)
//!
//! Copyright 2024 CarpAI Contributors
//! 
//! 声明: 本项目基于 carpai、opencode 和 Qwen-code 命令融合的基础上进行了深度重构
//! 
//! Licensed under the Apache License, Version 2.0.
//! 
//! This crate contains all business logic implementations for the CarpAI system.
//! It depends on `carpai-internal` (Layer 0: Pure Traits) and provides concrete
//! implementations using local storage and execution for CLI/development mode.
//!
//! ## Architecture
//!
//! carpai-cli / carpai-server (Layer 2: Products)
//!         |
//!         v
//!   carpai-core (Layer 1: Business Logic)  <-- THIS CRATE
//!         |
//!   +-- LocalFileSessionStore    (SessionStore impl)
//!   +-- LocalToolExecutor         (ToolExecutor impl)
//!   +-- SidecarInferenceBackend   (InferenceBackend impl)
//!   +-- LocalFileSystem          (VirtualFileSystem impl)
//!   +-- InProcessEventBus        (EventBus impl)
//!   +-- LocalMemoryBackend       (MemoryBackend impl)
//!   +-- CreativeCodeGenerator    (Qwencode-inspired)
//!
//!   +-- execute_agent_turn()     (Agent main loop)
//!   +-- build_local_agent_context()  (DI assembly)
//!
//!         v
//!   carpai-internal (Layer 0: Pure Traits)

// --- Configuration ---
pub mod config;

// --- Abort/Retry utilities ---
pub mod abort;
pub mod retry;

// --- Infrastructure (Batch 1) ---
pub mod id;
pub mod platform;
// Re-export id functions at crate level for session.rs compatibility
pub use id::{extract_session_name, new_id, new_memorable_session_id};
pub mod safety;
pub mod utils;

// --- Local Implementations (Layer 1) ---
// Phase 1A: Local implementations of core traits
pub mod in_process_event_bus;
pub mod local_file_session_store;
pub mod local_file_system;
pub mod local_memory_backend;
pub mod local_tool_executor;
pub mod sidecar_inference;

// --- Agent Loop ---
pub mod agent_loop;

// --- Agent System (Phase 1B) ---
pub mod agent;

// --- Memory System (Phase 1C - Partial) ---
pub mod memory;

// --- Session System (Phase 1C - Partial) ---
pub mod session;

// --- Completion System (Phase 1D) ---
pub mod completion;

// --- Tool System (Phase 1D) ---
pub mod tools;

// --- Refactoring Engine (Phase 1E) ---
pub mod refactoring;

// --- Code Analysis & AST (Phase 1E) ---
pub mod analysis;

// --- Git Integration (Phase 1E) ---
pub mod git;

// --- Error Handling (Phase 1E) ---
pub mod error;

// --- Performance Layer ---
pub mod performance;

// --- LSP Diagnostics (DeepSeek-TUI inspired) ---
pub mod lsp_engine;

// --- Bridge modules for session.rs migration ---
pub mod message_stub;
pub mod storage_stub;

// --- Bridge modules (Phase 1B — will be fully migrated in later phases) ---
pub mod rest_llm;
pub mod compilation_engine;
pub mod claude_agent_port;

// --- Mock Implementations (Wk6-8) ---
pub mod mock;

// ========================================================================
// Re-exports from carpai-internal (convenience layer)
// ========================================================================

// --- Core Types ---
pub use carpai_internal::{AgentContext, AgentContextBuilder, AppConfig, AppMode, RequestMetadata};

// --- Traits ---
pub use carpai_internal::{
    AuthProvider, CodeCompletion, EventBus, InferenceBackend, MemoryBackend, SessionStore,
    ToolExecutor, VirtualFileSystem,
};

// --- Session Types ---
pub use carpai_internal::{
    CompactionSnapshot, ContentBlock, LoadedSession, MessageRole, SessionError, SessionFilter,
    SessionId, SessionMeta, SessionMetaUpdate, SessionState, StoredMessage,
};

// --- Tool Types ---
pub use carpai_internal::{
    ExecutionMode, ToolCategory, ToolContext, ToolExecError, ToolExecutionRecord, ToolRequest,
    ToolResponse, ToolSchema, ValidationResult,
};

// --- Inference Types ---
pub use carpai_internal::{
    ChatCompletionRequest, ChatCompletionResponse, ChatContent, ChatMessage, ChatRole,
    CompletionTokenUsage, FallbackInfo, FallbackReason, LogProbs, ModelSelectionConstraints,
    QuotaUsage, RoutedModelInfo, StreamChunk, StreamChunkType, TokenLogProb, TokenUsage,
};

// --- FileSystem Types ---
pub use carpai_internal::{
    ContentMatch, FileEntry, FileMeta, FileWriteResult, FsError, FsEvent, SearchOptions,
    SearchResult,
};

// --- EventBus Types ---
pub use carpai_internal::{
    AgentTurnCompleted, AgentTurnStarted, BusEvent, BusEventEnvelope, BusHealth, BusSubscriber,
    EventBusError, FileModified, FileOperationType, InferenceCompleted, SessionCreated,
    SessionMessagesAppended, SessionStateChanged, SystemHealthChanged, SystemStatus, ToolExecuted,
};

// --- Memory Types ---
pub use carpai_internal::{
    CleanupOptions, CleanupResult, EnhancedMemoryEntry, EnhancedMemoryQuery, EnhancedMemoryStats,
    EnhancedMemoryUpdate, MemoryScope, Reinforcement, TrustLevel, VectorSearchOptions,
    VectorSearchResult,
};

// --- Auth Types ---
pub use carpai_internal::{ApiKeyValidator, AuthError, AuthToken, Permission, UserInfo, UserTier};

// ========================================================================
// Re-exports from carpai-core modules
// ========================================================================

// --- Config ---
pub use config::CoreConfig;

// --- Local Implementations (Phase 1A) ---
pub use in_process_event_bus::InProcessEventBus;
pub use local_file_session_store::LocalFileSessionStore;
pub use local_file_system::LocalFileSystem;
pub use local_memory_backend::LocalMemoryBackend;
pub use local_tool_executor::LocalToolExecutor;
pub use sidecar_inference::SidecarInferenceBackend;

// --- Agent Loop API ---
pub use agent_loop::{AgentTurnOutput, build_local_agent_context, execute_agent_turn};

// --- Agent System Re-exports (Phase 1B) ---
pub use agent::plan_mode::{PLAN_MODE_SYSTEM_PROMPT, Plan, PlanStep, StepStatus};
pub use agent::runtime::{AgentStatus, AutonomousAgent, CrossFileAgent};
pub use agent::skill_system::SkillRegistry;
pub use agent::sub_agents::{
    OrchestrationResult, ParallelTaskScheduler, SubAgentConfig, SubAgentResult, SubAgentStatus,
    SubAgentTask,
};
pub use agent::task::planner::TaskPlanner;

// --- Memory System Re-exports (Phase 1C) ---
pub use memory::core_types::{MemoryEntry, MemoryQuery, MemoryType};

// --- Session System Re-exports (Phase 1C) ---
pub use session::core_types::{
    CostSummary, GcConfig, GcResult, ImportResult, SessionCostTracker, SessionExport, SessionImport,
};

// --- Completion System Re-exports (Phase 1D) ---
pub use completion::AcceptanceTracker;
pub use completion::AutoFallbackRouter;
pub use completion::CompletionEngine;
pub use completion::CompletionOutput;
pub use completion::CompletionProvider;
pub use completion::ContextBuilder;
pub use completion::FimCandidate;
pub use completion::FimCompleter;
pub use completion::FimCompletionRequest;
pub use completion::FimCompletionResponse;
pub use completion::InferenceTarget;
pub use completion::LocalCompletionProvider;
pub use completion::SmartCompleter;

// --- Tool System Re-exports (Phase 1D) ---
pub use tools::ToolRegistry;
pub use tools::mcp::{
    AuditLogEntry, AuditLogFilter, AuditLogStats, AuditLogger, CallToolRequest, CallToolResult,
    InitializeRequest, InitializeResult, JsonRpcError, JsonRpcRequest, JsonRpcResponse,
    ListToolsResult, McpBridge, McpBridgeConfig, McpClient, McpClientConfig, McpManager, McpServer,
    McpServerConfig, McpToolDefinition, SharedMcpPool, ToolCallContent,
};
pub use tools::slash_command::{SlashCommand, SlashCommandExecution, SlashCommandRegistry};

// --- Refactoring Engine Re-exports (Phase 1E) ---
pub use refactoring::RefactorEngine;
pub use refactoring::{AtomicEditCoordinator, TransactionStatus};
pub use refactoring::{EditOperation, EditResult, IndentStyle, MatchStrategy};

// --- Analysis Re-exports (Phase 1E) ---
pub use analysis::CodeClassifier;
pub use analysis::ContextPruner;
pub use analysis::IncrementalIndex;
pub use analysis::ProactiveContextGatherer;

// --- Git Re-exports (Phase 1E) ---
pub use git::GitWorkflow;
pub use git::VersionManager;

// --- Error Handling Re-exports (Phase 1E) ---
pub use error::AllowlistManager;
pub use error::CarpaiError;
