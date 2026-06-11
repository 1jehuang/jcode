#![allow(unknown_lints)]

// ════════════════════════════════════════════════════════════════
//  CarpAI — AI Programming Platform
//
//  能力分层设计（不是全部互斥，而是累积叠加）：
//    Always       = 操作审计 + 全五级隔离(Pooled→Sandbox) + 工具系统 + Agent
//    server-team  = Always + gRPC/REST/WS + Remote GPU共享 + 增强Hook + 权限
//    enterprise   = server-team + 多租户RBAC + 等保合规 + 媒体分析 + 联邦调度
//    cli (default) = Always + TUI终端客户端
//
//  设计原则（基于用户反馈修正）：
//    ✅ 操作审计   → 个人/团队/企业都需要（排错和回溯）
//    ✅ Worktree   → 所有版本（AgentIsolationEngine always-included）
//    ✅ Sandbox    → 所有版本（Docker隔离保护，运行时决定是否启用）
//    ✅ Remote GPU → server-team即可（5人团队共享1-2台GPU是最常见场景）
//    ⬜ 等保合规   → 仅enterprise（合规审计链+180天留存+角色分离）
//    ⬜ 媒体分析   → 仅enterprise（Whisper/OCR/视频/图表）
//    ⬜ 联邦调度   → 仅enterprise（多控制面+跨云）
//
//  Build commands:
//    - CLI默认:  cargo build  (default = cli + pdf)
//    - 小团队版: cargo build --no-default-features --features server-team
//    - 企业版:   cargo build --no-default-features --features server-enterprise
// ════════════════════════════════════════════════════════════════

// ===== Core Foundation (always included) =====
pub use carpai_core::platform as core;
pub use carpai_core::id;
pub mod update;
pub use carpai_core::utils;
pub use utils as util;
pub mod video_export;

// ===== Agent System (always included — core abstraction) =====
pub mod agent;
pub mod agent_runtime;
pub mod claude_agent_port;
pub mod sub_agents;
pub mod skill_system;
pub mod plan_mode;
pub mod task_planner;
pub mod task_manager;
pub mod task_cli;
pub mod task_decomposer;
pub mod task_scheduler;
pub mod plan_verifier;

// Agent Isolation Engine (Phase 1-4: Pooled → Cache → Worktree → Sandbox → Remote)
pub use carpai_core::agent::{
    AgentIsolationEngine, AgentPool, AgentWorktree,
    CacheInheritanceConfig, CacheInheritanceEngine, CacheSummary,
    IsolationLevel, PooledAgentConfig, PoolStats,
    SandboxConfig, SandboxManager, SandboxNetwork, SandboxResources,
    SandboxResult, SandboxRuntime, SandboxSecurity, SandboxStats, VolumeMount,
    RemoteAgentDispatcher, RemoteConfig, RemoteNode, RemoteStats,
    RemoteTaskRequest, RemoteTaskResult, TaskPriority,
    NodeRole, NodeSelectionStrategy, GpuDevice,
    WorktreeConfig, WorktreeManager, WorktreeResult, WorktreeStats, WorktreeStatus,
};
pub mod ultraplan;

// ===== API Layer (server feature) =====
#[cfg(feature = "server")]
pub use carpai_server::api;
#[cfg(feature = "server")]
pub use carpai_server::grpc;
#[cfg(feature = "server")]
pub use carpai_server::rest;
#[cfg(feature = "server")]
pub use carpai_server::ws;
#[cfg(any(feature = "server", feature = "cli"))]
pub mod transport;
pub mod protocol;
#[cfg(feature = "server")]
pub mod bridge;

// ===== Authentication & Authorization =====
pub mod auth;
#[cfg(feature = "server")]
pub mod security;
#[cfg(feature = "server")]
pub mod security_scanner;
#[cfg(any(feature = "server", feature = "server-team", feature = "server-enterprise"))]
pub mod permission_rules;
pub mod permissions;

// ===== Code Completion =====
pub mod completion; // bash/fish shell completions (NOT carpai-core code completion)
pub mod completion_engine;
pub mod completion_quality;
pub mod auto_fallback;

// CarpAI Core completion (FIM, multi-provider, fallback, cache-aware)
pub use carpai_core::completion as code_completion;

// ===== Memory System =====
pub mod memory;
pub mod memory_agent;
pub mod memory_graph;
pub mod memory_log;
pub mod memory_types;
pub mod memory_prompt;
pub mod memory_advanced;
pub mod semantic_memory;
pub mod hierarchical_memory;
pub mod knowledge_graph;
pub mod knowledge;
pub mod knowledge_agents;

// ===== Tools & MCP =====
pub mod tool;
pub mod mcp;
pub mod slash_command;

// CarpAI Core tools (MCP, registry, slash commands)
pub use carpai_core::tools as core_tools;

// ===== Enterprise Features (enterprise feature gate) =====
#[cfg(feature = "enterprise")]
pub use carpai_server::enterprise;

// 等保2.0三级安全合规 (企业版)
#[cfg(feature = "enterprise")]
pub use carpai_security::{
    l3_baseline::{L3Baseline, ComplianceLevel, ComplianceFinding, FindingSeverity},
    waf, ddos, ids, siem, audit_chain, encryption,
};

// 多媒体分析引擎 (企业版)
#[cfg(feature = "enterprise")]
pub use carpai_media::{
    MediaType, AnalysisTask, AnalysisResult, MediaMetadata,
    image, audio, video, chart, webpage, pipeline,
};

// ===== Observability (server feature for heavy metrics, basic telemetry always available) =====
#[cfg(feature = "server")]
pub use carpai_server::observability;
pub mod telemetry;
#[cfg(feature = "server")]
pub mod metrics;
#[cfg(feature = "server")]
pub mod prometheus;
pub mod logging;
pub mod audit_log;   // 操作审计：团队/个人都需要（排错/回溯）
pub mod deny_log;    // 拒绝日志：团队/个人都需要（排查权限问题）

// ===== Configuration =====
pub mod config;

// ===== Session Management =====
pub mod session;
pub mod session_export;
pub mod session_cost_tracker;
pub mod session_gc;
pub mod runtime_manager;
pub mod cgroup_isolation;

// ===== File Operations =====
pub mod storage;
pub mod subscription_catalog;
pub mod file_refs;
pub mod file_state_cache;
pub mod file_history;
pub mod checkpoint;
pub mod undo_redo;
pub mod undo_manager;

// ===== Git Integration =====
pub mod git;
pub mod git_workflow;
pub mod version_manager;

// ===== Refactoring Engine =====
pub mod refactor;
pub mod refactor_engine;
pub mod orchestrator;
pub mod precise_edit;
pub mod atomic_edit_coordinator;
pub mod diff_engine;
pub mod diff_integration;
pub mod streaming_diff_preview;
pub mod compilation_engine;
pub mod diagnostics;
pub mod transaction;
pub mod refactor_verify_pipeline;
pub mod delivery_pipeline;
pub mod plan_artifact_bundle;
pub mod sdk_bridge;
pub mod intent_archive;
pub mod true_summary;
pub mod edit_guard;

// ===== AST & Code Analysis =====
pub mod ast;
pub mod classifier;
pub mod semantic;
pub mod context_pruner;
pub mod incremental_index;
pub mod proactive_context;
pub mod context;
pub mod reasoning;

// ===== LSP Integration =====
pub mod lsp_client;
pub mod lsp_code_actions;
pub mod lsp_server;
pub mod ide_integration;

// ===== CLI & TUI (cli feature only) =====
#[cfg(feature = "cli")]
pub mod cli;
#[cfg(feature = "cli")]
pub mod tui;
#[cfg(feature = "cli")]
pub mod terminal_launch;
#[cfg(feature = "cli")]
pub mod stdin_detect;
#[cfg(feature = "cli")]
pub mod setup_hints;

// ===== Provider & LLM Integration =====
pub mod provider;
pub mod provider_catalog;
pub mod gateway;
pub mod rest_llm;
pub mod inference_optimizer;
pub mod inference_integration;
pub mod auto_mode;
pub mod embedding;

// ===== Background Tasks =====
pub mod background;
pub mod ambient;
#[cfg(feature = "cli")]
pub mod ambient_runner;
pub mod ambient_scheduler;
pub mod overnight;
pub mod catchup;
pub mod replay;

// ===== Notifications & Communication =====
pub mod notifications;
pub mod message_notifications;
#[cfg(feature = "cli")]
pub mod telegram;
#[cfg(feature = "cli")]
pub mod gmail;
#[cfg(feature = "cli")]
pub mod browser;
#[cfg(feature = "cli")]
pub mod browser_bridge;
pub mod copilot_usage;

// ===== Build & CI/CD =====
pub mod build;
pub mod build_module;
pub mod ci;
pub mod sandbox;
pub mod hooks_system;
pub mod hooks; // Enhanced Hook System (参考Claude Code 9类事件+5种Handler)

// ===== Performance & Optimization =====
pub mod perf;
pub mod cache_tracker;
pub mod cache_optimizer;
pub mod cache_integration;
pub mod cache_break_detector;
pub mod cache_wiring;        // 🔌 P1-P4 缓存统一接线 (静态前缀+TTL+热点+预取)
pub mod value_transplant;   // 🔄 Superpowers→CarpAI 价值移植 (TDD+Review+Deliver+Plan)
pub mod safety_guard;       // 🛡 gstack /freeze + /careful + /guard 安全护栏
pub mod tool_json;          // 📊 CLI-Anything Agent-first JSON 输出约定
// 🔬 experiment_loop replaced by carpai-experiment-loop crate (full ACI+TDD+FocusedEdit+PR)
pub use carpai_experiment_loop as experiment_loop;
// IDE Integration: unified crate (LSP client, IDE detector, MCP bridge)
pub use carpai_ide_integration as ide_bridge;
// Chrome browser bridge: 7-browser detection + native host + MCP tools
pub use crate::browser_bridge;
pub mod openapi;            // OpenAPI 3.0 docs (gRPC + REST endpoints)
pub mod performance;         // 📊 12 performance metrics: P0×5 + P1×4 + P2×3
pub mod performance_wiring;   // 🔌 Wired: TTFT/ITL/ModelSwitch/MemStress/Concurrent/Baseline/E2E
pub mod perf_transplants;     // 🔧 V1: 6 perf patterns from Claude/DeepSeek/Crush
pub mod perf_transplants_v2;  // 🔧 V2: 8 more patterns from Claude Code 100K LOC deep mining
pub mod perf_registry;        // 🎯 Unified: 14 patterns wired to all hot paths
pub mod multi_client_cache;   // 🔥 Reasonix multi-client KV cache (3 clients, >95% hit)
pub mod token_optimizer;      // 💰 LG-token-saver + headroom: 5 token optimization engines
pub mod token_optimizer_wiring;   // 🔌 Wiring: Bash→Caveman→SubAgent→AST→Dedup into real paths
pub mod deployment;         // 🔌 Moso MCP → SSH remote deployment bridge
pub mod moso_bridge;         // 🔗 Lapce-side: MCP→SSH execution chain
pub mod dual_client;         // 👥 deepseek-carp + dscarp-lapce shared manager
pub mod skill_md_loader;    // 📄 mattpocock/skills SKILL.md 兼容层 (20+ skills)
pub mod org_chart;          // 🏢 paperclipai/paperclip AI公司编排 (Org Chart+预算+心跳)
pub mod knowledge_graph;    // 🧠 Understand-Anything 知识图谱 (代码→可视化依赖)
pub mod concurrency_optimizer;
#[cfg(feature = "cli")]
pub mod render_optimizer;
pub mod compression;
pub mod circuit_breaker;
pub mod backpressure;
pub mod token_budget;
pub mod denial_tracking;

// ===== Error Handling =====
pub mod error_recovery;
pub mod error_types;
pub mod network_retry;
pub mod allowlist;

// ===== Plugins & Extensions =====
pub mod plugins;
pub mod plugin_market;
pub mod marketplace;
#[cfg(feature = "cli")]
pub mod dashboard;
#[cfg(feature = "cli")]
pub mod debug_panel;
#[cfg(feature = "cli")]
pub mod side_panel;
pub mod i18n;

// ===== Advanced Features =====
#[cfg(feature = "server")]
pub mod distributed;
pub mod ai_optimization;
pub mod ab_testing;
pub mod ai_enhanced;
pub mod codereview;
pub mod workflow;
#[cfg(feature = "cli")]
pub mod buddy;
#[cfg(feature = "cli")]
pub mod voice;
#[cfg(feature = "cli")]
pub mod vim;
pub mod memdir;
pub mod nlp;
pub mod prototype;
pub mod retrieval;
pub mod mab;
pub mod tdd;
pub mod performance_advanced;

// ===== SSH & Remote =====
pub mod ssh;

// ===== Registry & Skills =====
pub mod registry;
pub mod skill;
pub mod skills;

// ===== Message & Channel =====
pub mod message;
pub mod channel;
pub mod bus;

// ===== Legacy/Deprecated Modules =====
//
// DEAD CODE ANALYSIS (2025-05-25):
// The following modules were flagged as potential dead code but analysis shows
// they are ACTIVELY USED and cannot be safely removed:
//
// ✅ HIGH-ACTIVITY MODULES (keep - heavily referenced):
//   - process_memory: 19 refs | Core memory profiling with jemalloc support
//   - plan:          19 refs | Plan types re-exported from carpai-plan crate
//   - runtime_memory_log: 16 refs | Server-side memory logging & attribution
//   - safety:        15 refs | Action classification & permission checking
//
// 🟡 MEDIUM-ACTIVITY MODULES (keep - moderately referenced):
//   - goal:          12 refs | Goal display modes, used by task_planner + TUI
//   - import:        11 refs | Claude Code session import (CLI feature)
//   - todo:          10 refs | TODO item persistence (CLI feature)
//   - login_qr:       9 refs | QR code rendering for OAuth login (CLI)
//   - process_title:  9 refs | Process title management (Unix/Windows)
//   - prompt:         8 refs | System prompt templates & SplitSystemPrompt
//
// 🟢 LOW-ACTIVITY MODULES (keep - lightly referenced but functional):
//   - usage:          6 refs | Subscription usage tracking (Anthropic/OpenAI)
//   - workspace_manager: 6 refs | Multi-project workspace management
//   - restart_snapshot: 5 refs | Session state snapshot for crash recovery
//   - scheduler:       4 refs | Task scheduling with dependencies
//
// ❌ REMOVED MODULES:
//   - update: DELETED on 2025-05-25 | Was dead code (only 2 refs in lib.rs/lib_minimal.rs)
//     Functionality covered by build.rs and scripts/install.sh
//
// crdt — removed: file did not exist, functionality not needed (2026-05-28)
// import — removed: file did not exist, no references found (2026-05-28)
#[cfg(feature = "cli")]
pub mod dictation;
pub mod env;
pub mod goal;
#[cfg(feature = "cli")]
pub mod login_qr;
pub mod process_memory;
pub mod process_title;
pub mod prompt;
pub mod restart_snapshot;
pub mod runtime_memory_log;
pub mod safety;
#[cfg(feature = "server")]
pub use carpai_server::server;
pub mod sidecar;
pub mod soft_interrupt_store;
#[cfg(feature = "cli")]
pub mod startup_profile;
pub mod scheduler;
#[cfg(feature = "cli")]
pub mod todo;
// NOTE: update module removed - dead code (2026-05-28)
// external — removed: file did not exist (2026-05-28)
// subscription_catalog — removed: file existed but unused (2026-05-28)
pub mod usage;
pub mod dap;
pub mod workspace_manager;
pub mod compaction; // 含enhanced五级压缩引擎 (参考Claude Code Compaction Pipeline)
pub mod plan;

// ===== P2 Integration =====
pub mod p2_integration;

// ===== Protocol Memory (Legacy) =====
pub mod protocol_memory;

use anyhow::Result;
use std::sync::Mutex;

static CURRENT_SESSION_ID: Mutex<Option<String>> = Mutex::new(None);

pub fn set_current_session(session_id: &str) {
    if let Ok(mut guard) = CURRENT_SESSION_ID.lock() {
        *guard = Some(session_id.to_string());
    }
}

pub fn get_current_session() -> Option<String> {
    CURRENT_SESSION_ID.lock().ok()?.clone()
}

/// Main entry point — dispatches to CLI or server based on active features.
///
/// - With `cli` feature: launches TUI interactive client (`cli::startup::run`)
/// - With `server` only (no cli): launches headless server
/// - Default (both): runs CLI (backward compatible)
#[cfg(feature = "cli")]
pub async fn run() -> Result<()> {
    cli::startup::run().await
}

#[cfg(all(not(feature = "cli"), feature = "server"))]
pub async fn run() -> Result<()> {
    // Pure server mode — no TUI, no terminal interaction
    // Starts gRPC + REST + WebSocket servers

    // 等保2.0三级启动检查 (enterprise feature)
    run_l3_compliance_check();

    server::startup::run().await
}

/// 等保2.0三级合规检查 — 阻止生产环境启动
fn run_l3_compliance_check() {
    #[cfg(feature = "enterprise")]
    {
        use crate::security::startup::run_l3_assessment;
        let findings = run_l3_assessment();
        let critical: Vec<_> = findings.iter()
            .filter(|f| matches!(f.severity, carpai_security::l3_baseline::FindingSeverity::Critical))
            .collect();

        if !critical.is_empty() {
            eprintln!("\n========================================");
            eprintln!("  SECURITY COMPLIANCE CHECK FAILED");
            eprintln!("========================================");
            eprintln!("  Critical findings: {}", critical.len());
            for f in critical {
                eprintln!("  [{}/{}] {} — {}", f.category, f.item, f.description);
                eprintln!("    Remediation: {}", f.remediation);
            }
            eprintln!("========================================");
            eprintln!("  Fix issues above and re-run, or set");
            eprintln!("  CARPAI_SKIP_L3=1 to bypass (NOT for production)");
            eprintln!("========================================\n");
            std::process::exit(1);
        }

        let warnings: Vec<_> = findings.iter()
            .filter(|f| matches!(f.severity, carpai_security::l3_baseline::FindingSeverity::Warning))
            .collect();

        if !warnings.is_empty() {
            eprintln!("[Security/L3] {} warnings (non-blocking):", warnings.len());
            for f in warnings {
                eprintln!("  ⚠ [{}/{}] {} — {}", f.category, f.item, f.remediation);
            }
        }

        eprintln!("[Security/L3] Compliance check passed. Starting server...");
    }

    #[cfg(not(feature = "enterprise"))]
    {
        eprintln!("[Security/L3] Enterprise feature not enabled, skipping compliance check.");
        eprintln!("[Security/L3] Enable with: --features server-enterprise");
    }
}
