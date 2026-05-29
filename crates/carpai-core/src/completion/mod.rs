//! CarpAI Code Completion System — FIM-enhanced multi-candidate completion with auto fallback
//!
//! This module provides the complete code completion pipeline for CarpAI:
//!
//! - **engine** — `CompletionEngine` with multi-provider abstraction (local Ollama, cloud APIs)
//! - **quality** — FIM format optimization, context building, multi-candidate ranking, acceptance tracking
//! - **fallback** — Auto fallback router (Local → Cloud inference switching with health checks)
//!
//! ## Architecture
//!
//! ```text
//! CompletionRequest
//!     │
//!     ▼
//! ┌──────────────┐    ┌──────────────────────┐
//! │  Engine      │───▶│  Quality Pipeline    │
//! │  (provider   │    │  (FIM + Context +    │
//! │   selection) │    │   Ranking + Tracker) │
//! └──────────────┘    └──────────────────────┘
//!       │                      │
//!       ▼                      ▼
//! ┌──────────────┐    ┌──────────────────────┐
//! │  Fallback    │    │  SmartCompleter      │
//! │  Router      │    │  (adaptive params)   │
//! └──────────────┘    └──────────────────────┘
//! ```

pub mod cache_aware;
pub mod cache_health;
pub mod cache_tracker;
pub mod deepseek_optimizer;
pub mod engine;
pub mod fallback;
pub mod moa_learner;
pub mod quality;

// ========================================================================
// Re-exports from carpai-internal (CodeCompletion trait & types)
// ========================================================================

pub use carpai_internal::completion::{
    CodeCompletion, CompletionCandidate, CompletionError, CompletionKind, CompletionRequest,
};

// ========================================================================
// Re-exports from sub-modules
// ========================================================================

// --- Engine ---
pub use engine::{CompletionEngine, CompletionOutput, CompletionProvider, LocalCompletionProvider};

// --- Quality ---
pub use quality::{
    AcceptanceTracker, CompletionContext, CompletionFeedback, ContextBuilder, FimCandidate,
    FimCompleter, FimCompletionRequest, FimCompletionResponse, ModelStats, SmartCompleter,
    completion_loop_stats,
};

// --- Fallback ---
pub use fallback::{AutoFallbackRouter, FallbackStatus, FallbackStrategy, InferenceTarget, ModelPerformance};

// --- Cache-Aware ---
pub use cache_aware::{CacheAwareContextBuilder, CacheEfficiency};

// --- Cache Tracker ---
pub use cache_tracker::{AggregateCacheStats, CacheHitTracker, ModelCacheStats};
