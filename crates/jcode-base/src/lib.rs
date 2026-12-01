//! `jcode-base`: foundational layer of the jcode application core.
//!
//! This crate holds the downward-closed set of modules that the upper
//! server/tool/agent layer (`jcode-app-core`) depends on: provider, auth,
//! config, session, message, memory, telemetry, and their supporting leaves.
//! Splitting it out lets the two halves compile as separate rustc units so the
//! largest compilation unit (and its peak memory) is roughly halved.
//!
//! `jcode-app-core` re-exports this crate via `pub use jcode_base::*`, so every
//! existing `crate::<module>` path in the upper layers keeps resolving.
//!
//! Purpose: Declare the foundational modules that jcode-app-core re-exports through pub use jcode_base::*.
//! Invariants: Module declarations only; registration grants no authority and adds no runtime state.
//! Outbound module/file tree:
//! crates/jcode-base/src/lib.rs
//! ├── crates/jcode-base/src/account_login.rs
//! ├── crates/jcode-base/src/agent_profile.rs
//! ├── crates/jcode-base/src/applets.rs
//! ├── crates/jcode-base/src/artifacts/mod.rs
//! ├── crates/jcode-base/src/auth/mod.rs
//! ├── crates/jcode-base/src/background.rs
//! ├── crates/jcode-base/src/browser.rs
//! ├── crates/jcode-base/src/browser_detect.rs
//! ├── crates/jcode-base/src/browser_safari.rs
//! ├── crates/jcode-base/src/bus.rs
//! ├── crates/jcode-base/src/cache_invalidation.rs
//! ├── crates/jcode-base/src/cache_tracker.rs
//! ├── crates/jcode-base/src/claude_live.rs
//! ├── crates/jcode-base/src/client_focus.rs
//! ├── crates/jcode-base/src/client_input.rs
//! ├── crates/jcode-base/src/cloud_environment.rs
//! ├── crates/jcode-base/src/compaction.rs
//! ├── crates/jcode-base/src/companion_client.rs
//! ├── crates/jcode-base/src/config.rs
//! ├── crates/jcode-base/src/console.rs
//! ├── crates/jcode-base/src/copilot_usage.rs
//! ├── crates/jcode-base/src/detected_emails.rs
//! ├── crates/jcode-base/src/embedding.rs
//! ├── crates/jcode-base/src/embedding_backend.rs
//! ├── crates/jcode-base/src/embedding_stub.rs
//! ├── crates/jcode-base/src/env.rs
//! ├── crates/jcode-base/src/extension_ports.rs
//! ├── crates/jcode-base/src/extension_runtime/mod.rs
//! ├── crates/jcode-base/src/external_auth.rs
//! ├── crates/jcode-base/src/file_history.rs
//! ├── crates/jcode-base/src/gateway.rs
//! ├── crates/jcode-base/src/generated_image.rs
//! ├── crates/jcode-base/src/github.rs
//! ├── crates/jcode-base/src/gmail.rs
//! ├── crates/jcode-base/src/goal.rs
//! ├── crates/jcode-base/src/google_calendar.rs
//! ├── crates/jcode-base/src/hooks.rs
//! ├── crates/jcode-base/src/id.rs
//! ├── crates/jcode-base/src/image_normalize.rs
//! ├── crates/jcode-base/src/import.rs
//! ├── crates/jcode-base/src/inherited_children.rs
//! ├── crates/jcode-base/src/instruction_sources.rs
//! ├── crates/jcode-base/src/jev.rs
//! ├── crates/jcode-base/src/kv_cache_monitor.rs
//! ├── crates/jcode-base/src/live_tests.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── crates/jcode-base/src/mcp/mod.rs
//! ├── crates/jcode-base/src/memory.rs
//! ├── crates/jcode-base/src/memory_agent.rs
//! ├── crates/jcode-base/src/memory_graph.rs
//! ├── crates/jcode-base/src/memory_jev.rs
//! ├── crates/jcode-base/src/memory_judge_metrics.rs
//! ├── crates/jcode-base/src/memory_log.rs
//! ├── crates/jcode-base/src/memory_rerank.rs
//! ├── crates/jcode-base/src/memory_types.rs
//! ├── crates/jcode-base/src/message.rs
//! ├── crates/jcode-base/src/mobile_runner.rs
//! ├── crates/jcode-base/src/mobile_sync.rs
//! ├── crates/jcode-base/src/model_pricing.rs
//! ├── crates/jcode-base/src/model_usage.rs
//! ├── crates/jcode-base/src/opencode_db.rs
//! ├── crates/jcode-base/src/output_style.rs
//! ├── crates/jcode-base/src/plan.rs
//! ├── crates/jcode-base/src/platform.rs
//! ├── crates/jcode-base/src/plugin.rs
//! ├── crates/jcode-base/src/plugin_components.rs
//! ├── crates/jcode-base/src/power_inhibit.rs
//! ├── crates/jcode-base/src/process_memory.rs
//! ├── crates/jcode-base/src/process_title.rs
//! ├── crates/jcode-base/src/prompt.rs
//! ├── crates/jcode-base/src/protocol.rs
//! ├── crates/jcode-base/src/provider/mod.rs
//! ├── crates/jcode-base/src/provider_activity.rs
//! ├── crates/jcode-base/src/provider_catalog.rs
//! ├── crates/jcode-base/src/recent_session_index.rs
//! ├── crates/jcode-base/src/registry.rs
//! ├── crates/jcode-base/src/runtime_activity.rs
//! ├── crates/jcode-base/src/runtime_memory_log.rs
//! ├── crates/jcode-base/src/safety.rs
//! ├── crates/jcode-base/src/scratch_maintenance.rs
//! ├── crates/jcode-base/src/session.rs
//! ├── crates/jcode-base/src/session_list_cache.rs
//! ├── crates/jcode-base/src/session_metrics.rs
//! ├── crates/jcode-base/src/session_telemetry.rs
//! ├── crates/jcode-base/src/side_panel.rs
//! ├── crates/jcode-base/src/sidecar.rs
//! ├── crates/jcode-base/src/skill.rs
//! ├── crates/jcode-base/src/skill_overrides.rs
//! ├── crates/jcode-base/src/soft_interrupt_store.rs
//! ├── crates/jcode-base/src/sponsors.rs
//! ├── crates/jcode-base/src/stdin_detect.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── crates/jcode-base/src/subscription_api.rs
//! ├── crates/jcode-base/src/subscription_catalog.rs
//! ├── crates/jcode-base/src/subscription_notice.rs
//! ├── crates/jcode-base/src/telegram.rs
//! ├── crates/jcode-base/src/terminal_launch.rs
//! ├── crates/jcode-base/src/todo.rs
//! ├── crates/jcode-base/src/transcript_sample.rs
//! ├── crates/jcode-base/src/transport/mod.rs
//! ├── crates/jcode-base/src/usage.rs
//! ├── crates/jcode-base/src/util.rs
//! └── crates/jcode-base/src/voice_intent.rs
//! Inbound consuming file tree:
//! crates/jcode-base/src/lib.rs
//! ├── crates/jcode-app-core/src/lib.rs
//! ├── crates/jcode-app-core/src/tool/feedback.rs
//! └── crates/jcode-app-core/src/tool/feedback/report.rs
// Tests hold the std env/home serialization lock across awaits on purpose.
#![cfg_attr(test, allow(clippy::await_holding_lock))]
#![allow(
    unknown_lints,
    clippy::collapsible_match,
    clippy::manual_checked_ops,
    clippy::unnecessary_sort_by,
    clippy::useless_conversion
)]

pub mod account_login;
pub mod agent_profile;
pub mod applets;
pub mod artifacts;
pub mod auth;
pub mod background;
pub mod browser;
pub mod browser_detect;
pub mod browser_safari;
pub mod bus;
pub mod cache_invalidation;
pub mod cache_tracker;
pub mod claude_live;
pub mod client_focus;
pub mod client_input;
pub mod cloud_environment;
pub mod compaction;
pub mod companion_client;
pub mod config;
pub mod console;
pub mod copilot_usage;
pub mod detected_emails;
#[cfg(feature = "embeddings")]
pub mod embedding;
pub mod embedding_backend;
#[cfg(not(feature = "embeddings"))]
pub mod embedding_stub;
pub mod env;
pub mod extension_ports;
pub mod extension_runtime;
pub mod external_auth;
pub mod file_history;
pub mod gateway;
pub mod generated_image;
pub mod github;
pub mod gmail;
pub mod goal;
pub mod google_calendar;
pub mod hooks;
pub mod id;
pub mod image_normalize;
pub mod import;
pub mod inherited_children;
pub mod instruction_sources;
pub mod jev;
pub mod kv_cache_monitor;
pub mod live_tests;
pub mod logging;
pub mod mcp;
pub mod memory;
pub mod memory_agent;
pub mod memory_graph;
pub mod memory_jev;
pub mod memory_judge_metrics;
pub mod memory_log;
pub mod memory_rerank;
pub mod memory_types;
pub mod message;
pub mod mobile_runner;
pub mod mobile_sync;
pub mod model_pricing;
pub mod model_usage;
pub mod opencode_db;
pub mod output_style;
pub mod plan;
pub mod platform;
pub mod plugin;
mod plugin_components;
pub mod power_inhibit;
pub mod process_memory;
pub mod process_title;
pub mod prompt;
pub mod protocol;
pub mod provider;
pub mod provider_activity;
pub mod provider_catalog;
pub mod recent_session_index;
pub mod registry;
pub mod runtime_activity;
pub mod runtime_memory_log;
pub mod safety;
pub mod scratch_maintenance;
pub mod session;
pub mod session_list_cache;
pub mod session_metrics;
pub mod session_telemetry;
pub mod side_panel;
pub mod sidecar;
pub mod skill;
pub mod skill_overrides;
pub mod soft_interrupt_store;
pub mod sponsors;
pub mod stdin_detect;
pub mod storage;
pub mod subscription_api;
pub mod subscription_catalog;
pub mod subscription_notice;
pub mod telegram;
pub mod telemetry {
    pub use jcode_telemetry_core::*;
}
pub mod terminal_launch;
pub mod todo;
pub mod transcript_sample;
pub mod transport;
pub mod usage;
pub mod util;
pub mod voice_intent;
#[cfg(not(feature = "embeddings"))]
pub use embedding_stub as embedding;
pub use jcode_core::{terminal_eprint, terminal_eprintln, terminal_print, terminal_println};
