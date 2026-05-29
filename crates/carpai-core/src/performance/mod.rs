//! CarpAI Performance Layer — caching, concurrency control, circuit breaking, backpressure, token budget

pub mod backpressure;
pub mod bug_detector;
pub mod cache_break_detector;
pub mod cache_integration;
pub mod cache_optimizer;
pub mod cache_tracker;
pub mod circuit_breaker;
pub mod compression;
pub mod concurrency;
pub mod denial_tracking;
pub mod perf;
pub mod token_budget;

// Re-export key public types from each module
pub use perf::{
    PerformanceTier, SyntheticSystemProfile, SystemProfile, TuiPerfPolicy, profile,
    synthetic_profile, tui_policy,
};

pub use backpressure::{
    BackpressureConfig, BackpressureController, BackpressureGuard, BackpressureMetrics,
    OverloadedError,
};
pub use cache_break_detector::{CacheBreakDetector, CacheBreakEvent, CacheMetrics};
pub use cache_optimizer::{CacheOptimizerConfig, CacheStats, TokenCacheEntry, TokenCacheOptimizer};
pub use cache_tracker::{CacheTracker, CacheViolation};
pub use circuit_breaker::{
    CircuitBreaker, CircuitBreakerConfig, CircuitBreakerManager, CircuitBreakerMetrics,
    CircuitState,
};
pub use compression::{
    CompressionConfig, CompressionStats, CompressionStrategy, ConversationCompressor,
    Message as CompressionMessage,
};
pub use concurrency::{ConcurrencyOptimizer, ConcurrencyStats, RequestPriority, RequestTask};
pub use denial_tracking::{
    DecisionMetadata, DecisionSource, DenialSnapshot, DenialTrackingState, PermissionCheckResult,
};
pub use token_budget::{
    BudgetDecision, CompletionEvent, DEFAULT_BUDGET_TOKENS, MAX_AUTO_CONTINUATIONS,
    TokenBudgetTracker,
};
