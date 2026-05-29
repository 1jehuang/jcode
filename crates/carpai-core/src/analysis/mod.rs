//! Code Analysis & AST - Business Logic Layer (Layer 1)
//!
//! This module contains code analysis and AST-related functionality:
//! - AST parsing and manipulation
//! - Code classification
//! - Context pruning for efficient prompting
//! - Incremental indexing
//! - Proactive context gathering

// --- AST & Classification ---
pub mod classifier;

// --- Context Management ---
pub mod context_pruner;
pub mod proactive_context;

// --- Indexing ---
pub mod incremental_index;

// Re-export key types
pub use classifier::{
    ClassificationRequest, ClassificationResponse, ClassificationResult,
    LlmClassifier as CodeClassifier,
};
pub use context_pruner::ContextPruner;
pub use incremental_index::{
    GlobalIndexer, IncrementalIndexConfig, IncrementalIndexer as IncrementalIndex,
};
pub use proactive_context::{
    ProactiveContextPredictor, ProactiveContextService as ProactiveContextGatherer,
};
