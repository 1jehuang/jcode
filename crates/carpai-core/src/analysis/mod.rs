//! Code Analysis & AST - Business Logic Layer (Layer 1)
//!
//! This module contains code analysis and AST-related functionality:
//! - AST parsing and manipulation
//! - Code classification
//! - Context pruning for efficient prompting
//! - Incremental indexing
//! - Proactive context gathering

// --- AST & Classification ---
pub mod ast_splitter;
pub mod browser_test;
pub mod classifier;
pub mod e2e_acceptance;

// --- Context Management ---
pub mod context_pruner;
pub mod proactive_context;

// --- Indexing ---
pub mod incremental_index;
pub mod merkle_dag;

// --- Search & Fusion ---
pub mod rrf_fusion;

// --- Architecture Analysis (GitNexus-inspired) ---
pub mod community_detect;
pub mod design_verify;
pub mod execution_flow;
pub mod lsp_feedback;
pub mod security_scanner;
pub mod tool_profile;

// --- Unified Engine ---
pub mod engine;

// Re-export key types
pub use engine::AnalysisEngine;
pub use tool_profile::{AgentRole, ToolProfileRegistry};

// Re-export Mermaid graph
pub use crate::memory::knowledge_graph::KnowledgeGraph;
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
