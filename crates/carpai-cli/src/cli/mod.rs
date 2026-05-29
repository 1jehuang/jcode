//! CLI command implementations (Batch 7a - Core modules migrated from src/cli/)

// Existing modules (already in carpai-cli)
pub mod chat;
pub mod ask;
pub mod completion;
pub mod serve;
pub mod creative;

// ✅ P0 Core modules - Migrated from src/cli/ (Batch 7a)
pub mod args;              // Command-line argument parsing
pub mod commands;          // Main command registry
pub mod dispatch;          // Command dispatcher
pub mod terminal;          // Terminal handling
pub mod output;            // Output formatting
pub mod tui_launch;        // TUI launch entry point
pub mod startup;           // Startup configuration
pub mod cli_flags;         // CLI flag definitions

// Auth and provider initialization (directories)
pub mod login;             // Login flow management
pub mod provider_init;     // Provider initialization (OAuth, API keys)

// P1 High-frequency commands (to be migrated in Batch 7b)
// pub mod p1_commands;
// pub mod enhanced;
// pub mod session_resume;
// pub mod code_nav;
// pub mod hot_exec;
// pub mod pipe_handler;
// pub mod slash_commands;

// P2 Professional features (to be migrated in Batch 7c, optional)
// pub mod p2_commands;
// pub mod debug;
// pub mod dap;
// pub mod git_commands;
// pub mod config_cmd;
// pub mod review_cmd;
// pub mod build_cmd;
// pub mod completion_gen;
// pub mod cost_tracker;
// pub mod task_manager;
// pub mod management_commands;
// pub mod expanded_cmds;
// pub mod claude_compat;
// pub mod print_mode;
// pub mod selfdev;
// pub mod extended_commands;
