//! Error Handling & Recovery - Business Logic Layer (Layer 1)
//!
//! This module provides comprehensive error handling:
//! - Error recovery strategies
//! - Network retry logic with exponential backoff
//! - Error type definitions
//! - Allowlist management for safe operations

// --- Error Types & Recovery ---
pub mod error_recovery;
pub mod error_types;

// --- Network ---
pub mod network_retry;

// --- Safety ---
pub mod allowlist;

// Re-export key types
pub use allowlist::AllowlistManager;
pub use error_recovery::{ClassifiedError, ErrorSeverity, RetryStrategy as RetryPolicy};
pub use error_types::{
    ConfigError, FileError, ProviderError as CarpaiError, SessionError as SessionErr,
    ToolExecuteError,
};
pub use network_retry::{NetworkWaitPlan, wait_until_probably_online};
