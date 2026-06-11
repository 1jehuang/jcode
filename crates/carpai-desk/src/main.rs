//! carpai-desk v1.0 — CarpAI Desktop Editor (Floem + Lapce Fork)
//!
//! P2 Integration:
//!   - AI Chat Panel → wired to CarpAI Agent (via AiHub)
//!   - Inline Diff Preview → wired to DesignRing diff output (via editor/diff.rs)
//!   - LSP Real-time Diagnostics → wired to GLOBAL_LSP_FEEDBACK (via problem_view)
//!   - MCP Bridge → carp_bridge.rs for tool execution
//!   - gRPC SDK → carpai_integration.rs for server communication

use std::sync::Arc;

fn main() -> anyhow::Result<()> {
    // Initialize tracing
    tracing_subscriber::fmt::init();
    
    // P2-1: Launch Floem Application with AI Panel + LSP + Diff editors
    // The app.rs (168KB) handles the full application lifecycle:
    //   - Window creation and management
    //   - Tabbed editor layout with split panes
    //   - AI Chat panel (chat_view.rs 78KB)
    //   - Problem/Diagnostic panel (problem_view.rs) ← wired to GLOBAL_LSP_FEEDBACK
    //   - Diff editor (editor/diff.rs 18KB) ← wired to DesignRing output
    //   - LSP integration (carpai-lsp-proxy/)
    //   - Code completion, hover, goto-definition
    //   - Terminal integration (Alacritty)
    //   - MCP bridge (carp_bridge.rs)
    //   - gRPC bridge (carpai_integration.rs)
    
    carpai_ui::app::launch()
        .map_err(|e| anyhow::anyhow!("Failed to launch carpai-desk: {}", e))?;
    
    Ok(())
}
