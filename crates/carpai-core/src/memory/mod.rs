//! Memory System - Business Logic Layer (Layer 1)
//!
//! This module contains all memory-related business logic implementations.

pub mod advanced;
pub mod auto_dream;
pub mod agent;
pub mod semantic_memory;
pub mod llm_backend;
pub mod compaction;
pub mod core_types;
pub mod graph;
pub mod hierarchical;
pub mod knowledge;
pub mod knowledge_agents;
pub mod knowledge_graph;
pub mod log;
pub mod prompt;
pub mod protocol;
pub mod semantic;
pub mod types;

// Re-export key types (aligned with actual file contents)
pub use core_types::{
    CleanupOptions, CleanupResult, EnhancedMemoryEntry, EnhancedMemoryQuery, MemoryEntry,
    MemoryQuery, MemoryScope, MemoryStats, MemoryType, MemoryUpdate, TrustLevel,
    VectorSearchResult,
};
pub use advanced::AdvancedMemoryOps;
pub use agent::MemoryAgent;
pub use compaction::MemoryCompactor;
pub use graph::KnowledgeGraph;
pub use hierarchical::HierarchicalMemory;
pub use knowledge::KnowledgeBase;
pub use knowledge_agents::KnowledgeAgent;
pub use knowledge_graph::{EdgeType, NodeType};
pub use log::MemoryLog;
pub use prompt::MemoryPromptBuilder;
pub use semantic::{EdgeRelation, MemoryEdge, MemoryGraph, MemoryGraphStats, MemoryNode, MemoryNodeType, MemorySearchResult};
