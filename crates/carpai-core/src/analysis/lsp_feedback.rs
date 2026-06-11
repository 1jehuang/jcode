//! LSP Diagnostic Feedback Loop — DeepSeek-TUI inspired context injection
//!
//! DeepSeek-TUI's key insight: LSP diagnostics aren't just displayed to the
//! user — they're injected back into the next turn's model context. This
//! creates a closed feedback loop where the agent learns from its mistakes
//! immediately.
//!
//! ## Flow
//!
//! Agent edits file → LSP parses → diagnostics produced
//!   → next agent turn: diagnostics auto-injected into context
//!   → agent sees "error: missing type annotation at line 42" in its prompt
//!   → agent fixes the error without user intervention

use std::collections::HashMap;

/// An LSP diagnostic to inject into the next turn's context
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LspContextInjection {
    pub file: String,
    pub diagnostics: Vec<DiagnosticEntry>,
    pub total_errors: usize,
    pub total_warnings: usize,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DiagnosticEntry {
    pub line: usize,
    pub column: usize,
    pub severity: DiagnosticSeverity,
    pub message: String,
    pub code: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
    Hint,
}

/// LSP diagnostic feedback engine — now wired into agent_loop.rs GLOBAL_LSP_FEEDBACK
pub struct LspFeedbackEngine {
    /// File → latest diagnostics (cleared after injection)
    pending_diagnostics: HashMap<String, LspContextInjection>,
    /// Whether to auto-inject diagnostics into context
    auto_inject: bool,
}

impl LspFeedbackEngine {
    pub fn new() -> Self {
        Self {
            pending_diagnostics: HashMap::new(),
            auto_inject: true,
        }
    }

    /// Record diagnostics from an LSP server response
    pub fn record_diagnostics(&mut self, file: &str, errors: Vec<DiagnosticEntry>, warnings: Vec<DiagnosticEntry>) {
        let total_errors = errors.len();
        let total_warnings = warnings.len();

        let mut all = errors;
        all.extend(warnings);

        if all.is_empty() { return; }

        self.pending_diagnostics.insert(file.to_string(), LspContextInjection {
            file: file.to_string(),
            diagnostics: all,
            total_errors,
            total_warnings,
        });
    }

    /// Build context injection string for the next agent turn.
    /// After calling, diagnostics are cleared (consumed).
    pub fn build_context_injection(&mut self) -> String {
        if self.pending_diagnostics.is_empty() {
            return String::new();
        }

        let mut ctx = String::from("\n\n## Recent LSP Diagnostics\n");
        ctx.push_str("The following issues were detected after your last edit. Please fix them:\n\n");

        for (file, injection) in self.pending_diagnostics.drain() {
            ctx.push_str(&format!("### {}\n", file));
            ctx.push_str(&format!("Errors: {}, Warnings: {}\n", injection.total_errors, injection.total_warnings));

            for diag in injection.diagnostics.iter().take(5) {
                let prefix = match diag.severity {
                    DiagnosticSeverity::Error => "❌ ERROR",
                    DiagnosticSeverity::Warning => "⚠️ WARNING",
                    DiagnosticSeverity::Info => "ℹ️ INFO",
                    DiagnosticSeverity::Hint => "💡 HINT",
                };
                ctx.push_str(&format!("  {} L{}:{} — {}\n",
                    prefix, diag.line, diag.column, diag.message));
            }

            if injection.diagnostics.len() > 5 {
                ctx.push_str(&format!("  ... and {} more\n", injection.diagnostics.len() - 5));
            }
        }

        ctx
    }

    /// Check if there are pending diagnostics to inject
    pub fn has_pending(&self) -> bool {
        !self.pending_diagnostics.is_empty()
    }

    /// Get count of files with pending diagnostics
    pub fn pending_count(&self) -> usize {
        self.pending_diagnostics.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_record_and_build() {
        let mut engine = LspFeedbackEngine::new();
        engine.record_diagnostics("src/auth.rs",
            vec![DiagnosticEntry {
                line: 42, column: 10,
                severity: DiagnosticSeverity::Error,
                message: "missing type annotation".into(),
                code: Some("E0282".into()),
            }],
            vec![DiagnosticEntry {
                line: 15, column: 1,
                severity: DiagnosticSeverity::Warning,
                message: "unused variable".into(),
                code: None,
            }],
        );

        assert!(engine.has_pending());
        let ctx = engine.build_context_injection();
        assert!(ctx.contains("ERROR"));
        assert!(ctx.contains("WARNING"));
        assert!(!engine.has_pending()); // consumed after build
    }
}
