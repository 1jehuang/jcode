//! Agent System - Business Logic Layer (Layer 1)
//!
//! This module contains all agent-related business logic implementations:
//! - Core Agent types and state management
//! - Runtime execution loop (对标 Claude Code queryLoop)
//! - Sub-agent orchestration (parallel task execution)
//! - Skill system integration
//! - Plan mode support
//! - Task planning, decomposition, scheduling, and verification

// --- Core Agent Types ---
pub mod async_engine;
pub mod concurrency_integration;
pub mod cross_file_repair;
pub mod issue_driven;
pub mod karpathy_principles;
pub mod parallel_coordinator;
pub mod permission_mode;
pub mod plan_mode;
pub mod reasoning_rules;
pub mod runtime;
pub mod quality_gate;
pub mod self_audit;
pub mod self_correct;
pub mod self_learn;
pub mod skill_optimizer;
pub mod skill_system;
pub mod streaming;
pub mod sub_agents;

// Phase 1+2+3+4: Agent Isolation — Pooled + Cache + Worktree + Remote + Sandbox
pub use carpai_tool_core::agent_isolation::{
    AgentIsolationEngine, AgentPool, AgentWorktree,
    CacheInheritanceConfig, CacheInheritanceEngine, CacheSummary,
    GpuDevice, IsolationLevel, NodeRole, NodeSelectionStrategy,
    PooledAgentConfig, PoolStats,
    RemoteAgentDispatcher, RemoteConfig, RemoteNode, RemoteStats,
    RemoteTaskRequest, RemoteTaskResult, TaskPriority,
    SandboxConfig, SandboxManager, SandboxNetwork, SandboxResources,
    SandboxResult, SandboxRuntime, SandboxSecurity, SandboxStats, VolumeMount,
    WorktreeConfig, WorktreeManager, WorktreeResult, WorktreeStats, WorktreeStatus,
};

// --- Task Planning System ---
pub mod task {
    pub mod decomposer;
    pub mod manager;
    pub mod planner;
    pub mod scheduler;
    pub mod ultraplan;
    pub mod verifier;
}

// Re-export key public types for convenience
pub use plan_mode::{PLAN_MODE_SYSTEM_PROMPT, Plan, PlanModeState, PlanStep, StepStatus};
pub use runtime::{AgentStatus, AutonomousAgent, CrossFileAgent};
pub use skill_system::SkillRegistry;
pub use sub_agents::{
    OrchestrationResult, ParallelTaskScheduler, SubAgentConfig, SubAgentResult, SubAgentStatus,
    SubAgentTask,
};

// Parallel agent coordinator
pub use parallel_coordinator::{
    CoordinatorProgress, CoordinatorStatus, ParallelAgentCoordinator, ParallelTask,
    ParallelTaskResult,
};

// Task system re-exports
pub use task::decomposer::TaskDecomposer;
pub use task::manager::TaskManager;
pub use task::planner::TaskPlanner;
pub use task::scheduler::TaskScheduler;
pub use task::verifier::PlanVerifier;
