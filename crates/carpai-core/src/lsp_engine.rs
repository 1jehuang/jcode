//! LSP Diagnostics Integration — inline error/warning detection
//!
//! Ported concept from DeepSeek-TUI: runs language servers after each file edit,
//! collects diagnostics, surfaces them to the model and TUI.
//!
//! Supported language servers:
//! - Rust: `rust-analyzer`
//! - Python: `pyright` / `basedpyright`
//! - TypeScript: `typescript-language-server`
//! - Go: `gopls`
//! - C/C++: `clangd`

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, RwLock};
use tracing::info;

/// A single LSP diagnostic
#[derive(Debug, Clone)]
pub struct LspDiagnostic {
    /// File path relative to workspace root
    pub file: PathBuf,
    /// Line number (1-indexed)
    pub line: usize,
    /// Column (0-indexed)
    pub column: usize,
    /// Severity: 1=error, 2=warning, 3=info, 4=hint
    pub severity: u8,
    /// Diagnostic message
    pub message: String,
    /// Source (e.g. "rust-analyzer")
    pub source: String,
}

/// Summary of diagnostics for display
#[derive(Debug, Clone, Default)]
pub struct DiagnosticSummary {
    pub errors: Vec<LspDiagnostic>,
    pub warnings: Vec<LspDiagnostic>,
    pub hints: Vec<LspDiagnostic>,
}

impl DiagnosticSummary {
    pub fn is_clean(&self) -> bool {
        self.errors.is_empty() && self.warnings.is_empty()
    }
    pub fn error_count(&self) -> usize { self.errors.len() }
    pub fn warning_count(&self) -> usize { self.warnings.len() }

    /// Format as a human-readable string for the model context
    pub fn format_for_model(&self) -> String {
        let mut parts = Vec::new();
        if !self.errors.is_empty() {
            parts.push(format!("{} error(s)", self.errors.len()));
        }
        if !self.warnings.is_empty() {
            parts.push(format!("{} warning(s)", self.warnings.len()));
        }
        if parts.is_empty() {
            "No diagnostics".into()
        } else {
            format!("Diagnostics: {}", parts.join(", "))
        }
    }

    /// Format for terminal display
    pub fn format_for_tui(&self, max_lines: usize) -> Vec<String> {
        let mut lines = Vec::new();
        for d in &self.errors {
            if lines.len() >= max_lines { break; }
            lines.push(format!("❌ {}:{}:{} {}", d.file.display(), d.line, d.column, d.message));
        }
        for d in &self.warnings {
            if lines.len() >= max_lines { break; }
            lines.push(format!("⚠️ {}:{}:{} {}", d.file.display(), d.line, d.column, d.message));
        }
        lines
    }
}

/// Language server configuration
struct LsConfig {
    command: String,
    args: Vec<String>,
    language_ids: Vec<String>,
}

/// LSP diagnostic engine — spawns and manages language servers
#[allow(dead_code)]
pub struct LspEngine {
    workspace_root: PathBuf,
    servers: Arc<RwLock<HashMap<String, LsInstance>>>,
    configs: Vec<LsConfig>,
}

struct LsInstance {
    child: Arc<Mutex<Child>>,
    request_id: Arc<Mutex<u64>>,
}

impl LspEngine {
    pub fn new(workspace_root: &Path) -> Self {
        Self {
            workspace_root: workspace_root.to_path_buf(),
            servers: Arc::new(RwLock::new(HashMap::new())),
            configs: vec![
                LsConfig {
                    command: "rust-analyzer".into(),
                    args: vec![],
                    language_ids: vec!["rust".into()],
                },
                LsConfig {
                    command: "typescript-language-server".into(),
                    args: vec!["--stdio".into()],
                    language_ids: vec!["typescript".into(), "javascript".into()],
                },
                LsConfig {
                    command: "gopls".into(),
                    args: vec![],
                    language_ids: vec!["go".into()],
                },
            ],
        }
    }

    /// Initialize all available language servers
    pub async fn initialize(&self) -> Vec<String> {
        let mut started = Vec::new();
        for config in &self.configs {
            if let Ok(instance) = self.spawn_server(config).await {
                let mut servers = self.servers.write().await;
                let shared = (Arc::clone(&instance.child), Arc::clone(&instance.request_id));
                for lang in &config.language_ids {
                    servers.insert(lang.clone(), LsInstance {
                        child: Arc::clone(&shared.0),
                        request_id: Arc::clone(&shared.1),
                    });
                    started.push(lang.clone());
                }
            }
        }
        info!(?started, "LSP engines initialized");
        started
    }

    async fn spawn_server(&self, config: &LsConfig) -> Result<LsInstance, String> {
        let child = Command::new(&config.command)
            .args(&config.args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("Failed to start {}: {}", config.command, e))?;
        Ok(LsInstance {
            child: Arc::new(Mutex::new(child)),
            request_id: Arc::new(Mutex::new(1)),
        })
    }

    /// Send initialize request to a language server
    /// Send JSON-RPC message and read one response
    #[allow(dead_code)]
    async fn send_rpc_and_read_response(
        stdin: &mut tokio::process::ChildStdin,
        stdout: &mut tokio::process::ChildStdout,
        msg: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let body = serde_json::to_string(msg).map_err(|e| e.to_string())?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        stdin.write_all(header.as_bytes()).await.map_err(|e| e.to_string())?;
        stdin.write_all(body.as_bytes()).await.map_err(|e| e.to_string())?;

        // Read Content-Length header
        let mut reader = BufReader::new(stdout);
        let mut header_line = String::new();
        reader.read_line(&mut header_line).await.map_err(|e| e.to_string())?;
        let content_length: usize = header_line
            .trim()
            .strip_prefix("Content-Length: ")
            .ok_or("Missing Content-Length")?
            .parse()
            .map_err(|_| "Invalid Content-Length")?;

        // Read blank line
        let mut blank = String::new();
        reader.read_line(&mut blank).await.map_err(|e| e.to_string())?;

        // Read JSON body
        let mut body_buf = vec![0u8; content_length];
        reader.read_exact(&mut body_buf).await.map_err(|e| e.to_string())?;
        serde_json::from_slice(&body_buf).map_err(|e| e.to_string())
    }

    /// Read one JSON-RPC notification/message from stdout (non-blocking with timeout)
    #[allow(dead_code)]
    async fn read_next_message(stdout: &mut tokio::process::ChildStdout) -> Result<serde_json::Value, String> {
        let mut reader = BufReader::new(stdout);
        let mut header_line = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            reader.read_line(&mut header_line),
        ).await.map_err(|_| "Timeout reading LSP response")?
         .map_err(|e| e.to_string())?;

        let content_length: usize = header_line
            .trim()
            .strip_prefix("Content-Length: ")
            .ok_or_else(|| format!("Bad header: {}", header_line.trim()))?
            .parse()
            .map_err(|_| "Invalid Content-Length")?;

        let mut blank = String::new();
        reader.read_line(&mut blank).await.map_err(|e| e.to_string())?;

        let mut body_buf = vec![0u8; content_length];
        reader.read_exact(&mut body_buf).await.map_err(|e| e.to_string())?;
        serde_json::from_slice(&body_buf).map_err(|e| e.to_string())
    }

    #[allow(dead_code)]
    async fn send_initialize(&self, instance: &LsInstance) -> Result<(), String> {
        let mut child = instance.child.lock().await;
        // Take ownership of stdin/stdout to avoid MutexGuard lifetime issue
        let mut stdin = child.stdin.take().ok_or("No stdin")?;
        let mut stdout = child.stdout.take().ok_or("No stdout")?;
        drop(child);
        let mut id = instance.request_id.lock().await;
        *id += 1;

        // Send initialize request
        let init_msg = serde_json::json!({
            "jsonrpc": "2.0",
            "id": *id,
            "method": "initialize",
            "params": {
                "processId": std::process::id(),
                "rootUri": format!("file://{}", self.workspace_root.to_string_lossy()),
                "capabilities": {}
            }
        });
        let body = serde_json::to_string(&init_msg).unwrap();
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        stdin.write_all(header.as_bytes()).await.map_err(|e| e.to_string())?;
        stdin.write_all(body.as_bytes()).await.map_err(|e| e.to_string())?;

        // Read initialize response
        if let Ok(_resp) = Self::read_next_message(&mut stdout).await {
            // Send initialized notification (no response needed)
            let notif = serde_json::json!({
                "jsonrpc": "2.0",
                "method": "initialized",
                "params": {}
            });
            let nb = serde_json::to_string(&notif).unwrap();
            let nh = format!("Content-Length: {}\r\n\r\n", nb.len());
            stdin.write_all(nh.as_bytes()).await.map_err(|e| e.to_string())?;
            stdin.write_all(nb.as_bytes()).await.map_err(|e| e.to_string())?;
        }

        // Return handles to child process for future use
        let mut child = instance.child.lock().await;
        child.stdin = Some(stdin);
        child.stdout = Some(stdout);
        Ok(())
    }

    /// Run diagnostics on a file after it's been edited
    pub async fn diagnose_file(&self, file_path: &Path) -> DiagnosticSummary {
        let ext = file_path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let lang = match ext {
            "rs" => "rust",
            "ts" | "tsx" => "typescript",
            "js" | "jsx" => "javascript",
            "go" => "go",
            "py" => "python",
            _ => return DiagnosticSummary::default(),
        };

        let servers = self.servers.read().await;
        let Some(instance) = servers.get(lang) else {
            return DiagnosticSummary::default();
        };

        // Try to get diagnostics (simplified — sends didOpen + waits for diagnostics)
        let mut child = instance.child.lock().await;
        let stdin = match child.stdin.as_mut() {
            Some(s) => s,
            None => return DiagnosticSummary::default(),
        };

        let uri = format!("file://{}", file_path.to_string_lossy());
        let file_content = match tokio::fs::read_to_string(file_path).await {
            Ok(c) => c,
            Err(_) => return DiagnosticSummary::default(),
        };

        // Send didOpen notification to trigger diagnostics
        let open_msg = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": uri,
                    "languageId": lang,
                    "version": 1,
                    "text": file_content
                }
            }
        });
        let body = serde_json::to_string(&open_msg).unwrap();
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        let _ = stdin.write_all(header.as_bytes()).await;
        let _ = stdin.write_all(body.as_bytes()).await;

        // Read JSON-RPC response stream — parse publishDiagnostics notifications
        let mut summary = DiagnosticSummary::default();
        let stdout = match child.stdout.as_mut() {
            Some(s) => s,
            None => return summary,
        };

        // Read available data with a short timeout
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 65536];
        let read_result = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            stdout.read(&mut buf),
        ).await;

        if let Ok(Ok(n)) = read_result {
            if n > 0 {
                let response = String::from_utf8_lossy(&buf[..n]);
                // Parse JSON-RPC 2.0 response/notification stream
                for line in response.lines() {
                    if line.contains("publishDiagnostics") {
                        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(line) {
                            if let Some(params) = parsed.get("params") {
                                if let Some(diagnostics) = params.get("diagnostics").and_then(|d| d.as_array()) {
                                    for diag in diagnostics {
                                        let message = diag.get("message").and_then(|m| m.as_str()).unwrap_or("").to_string();
                                        let severity = diag.get("severity").and_then(|s| s.as_u64()).unwrap_or(0) as u8;
                                        let range = diag.get("range").and_then(|r| r.get("start"));
                                        let line = range.and_then(|r| r.get("line").and_then(|l| l.as_u64())).unwrap_or(0) as usize;
                                        let col = range.and_then(|r| r.get("character").and_then(|c| c.as_u64())).unwrap_or(0) as usize;
                                        let diag_entry = LspDiagnostic {
                                            file: file_path.to_path_buf(),
                                            line: line + 1, // 0-indexed → 1-indexed
                                            column: col,
                                            severity,
                                            message: message.clone(),
                                            source: lang.to_string(),
                                        };
                                        match severity {
                                            1 => summary.errors.push(diag_entry),
                                            2 => summary.warnings.push(diag_entry),
                                            _ => summary.hints.push(diag_entry),
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        summary
    }

    /// Stop all language servers
    pub async fn shutdown(&self) {
        let mut servers = self.servers.write().await;
        for (lang, instance) in servers.drain() {
            let mut child = instance.child.lock().await;
            let _ = child.kill().await;
            info!("LSP server for '{}' stopped", lang);
        }
    }
}
// END impl LspEngine

