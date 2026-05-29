//! Session System - Business Logic Layer (Layer 1)
//!
//! This module contains all session-related business logic implementations:
//! - Session CRUD operations
//! - Session export/import
//! - Cost tracking
//! - Garbage collection
//! - Runtime management

// --- Core Session Types ---
pub mod compat;
pub mod core_types;

// --- Session Components ---
pub mod cost_tracker;
pub mod export;
pub mod gc;
pub mod runtime_manager;
pub mod session_core;
// session_main_full: depends on 11 inline sub-module files not yet in carpai-core
// pub mod session_main_full;

// Re-export key types from compat (migrated from root src/session.rs)
pub use compat::{Session, SessionId, SessionStatus, StoredReplayEventKind};

// Re-export key types from core_types
pub use core_types::{
    CostSummary, GcConfig, GcResult, ImportResult, RuntimeState, SessionExport,
    SessionImport,
};

// Re-export components
pub use cost_tracker::{SessionCostState, SessionCostTracker};
pub use gc::SessionGc;
pub use runtime_manager::{
    active_session_ids, find_active_session_id_by_pid, register_active_pid,
    unregister_active_pid, ActiveSession, SessionRuntimeManager, SessionStats,
};
