//! Lightweight Language Server Protocol client for diagnostics and navigation.
//!
//! Servers are spawned lazily over stdio, one per `(language, root, command)`,
//! kept warm for a short idle timeout, and shared across sessions. The aim is
//! fast targeted feedback (diagnostics after edits, hover/definition/
//! references on demand), not a full IDE: only publishDiagnostics and a few
//! position requests are implemented.

use anyhow::{Context, Result, anyhow, bail};
use crate::config::{LspConfig, LspServerConfig};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, oneshot};

/// A diagnostic normalized from `textDocument/publishDiagnostics`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LspDiagnostic {
    /// 1-based line.
    pub line: u32,
    /// 1-based column.
    pub column: u32,
    /// 1-based end line.
    pub end_line: u32,
    /// 1-based end column.
    pub end_column: u32,
    /// `error`, `warning`, `info`, or `hint`.
    pub severity: &'static str,
    pub message: String,
    pub source: Option<String>,
    pub code: Option<String>,
}

impl LspDiagnostic {
    fn is_actionable(&self) -> bool {
        matches!(self.severity, "error" | "warning")
    }
}

/// Result of a diagnostics query.
#[derive(Debug, Clone)]
pub(crate) struct DiagnosticsResult {
    pub diagnostics: Vec<LspDiagnostic>,
    /// False when the server did not publish fresh diagnostics before the wait
    /// elapsed; the returned list is the last cached publication.
    pub fresh: bool,
    pub server: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PositionAction {
    Hover,
    Definition,
    References,
}

struct BuiltinServer {
    id: &'static str,
    command: &'static str,
    args: &'static [&'static str],
    extensions: &'static [&'static str],
    root_markers: &'static [&'static str],
}

const BUILTIN_SERVERS: &[BuiltinServer] = &[
    BuiltinServer {
        id: "rust",
        command: "rust-analyzer",
        args: &[],
        extensions: &[".rs"],
        root_markers: &["Cargo.lock", "Cargo.toml"],
    },
    BuiltinServer {
        id: "typescript",
        command: "typescript-language-server",
        args: &["--stdio"],
        extensions: &[".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"],
        root_markers: &["tsconfig.json", "jsconfig.json", "package.json"],
    },
    BuiltinServer {
        id: "python",
        command: "pyright-langserver",
        args: &["--stdio"],
        extensions: &[".py", ".pyi"],
        root_markers: &["pyproject.toml", "setup.py", "setup.cfg", "requirements.txt"],
    },
    BuiltinServer {
        id: "go",
        command: "gopls",
        args: &[],
        extensions: &[".go"],
        root_markers: &["go.mod"],
    },
    BuiltinServer {
        id: "c",
        command: "clangd",
        args: &[],
        extensions: &[".c", ".h", ".cc", ".cpp", ".cxx", ".hpp", ".hh", ".hxx"],
        root_markers: &["compile_commands.json", "compile_flags.txt", ".git"],
    },
];

/// A fully resolved server launch plan for one file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedServer {
    language_id: String,
    command: String,
    args: Vec<String>,
    root: PathBuf,
    root_uri: String,
}

impl ResolvedServer {
    fn key(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.language_id,
            self.root.display(),
            self.command,
            self.args.join("\u{1f}")
        )
    }
}

fn extension_of(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| format!(".{}", ext.to_ascii_lowercase()))
}

fn extension_matches(list: &[String], ext: &str) -> bool {
    list.iter().any(|item| {
        let item = item.trim().to_ascii_lowercase();
        if item.is_empty() {
            return false;
        }
        let normalized = if item.starts_with('.') {
            item
        } else {
            format!(".{item}")
        };
        normalized == ext
    })
}

/// Find the nearest ancestor directory containing any root marker.
fn find_root(path: &Path, markers: &[&str]) -> PathBuf {
    let start = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let canonical = std::fs::canonicalize(&start).unwrap_or(start);
    let mut dir = if canonical.is_dir() {
        canonical.as_path()
    } else {
        canonical.parent().unwrap_or(Path::new("/"))
    };
    loop {
        if markers.iter().any(|marker| dir.join(marker).exists()) {
            return dir.to_path_buf();
        }
        match dir.parent() {
            Some(parent) => dir = parent,
            None => break,
        }
    }
    canonical
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn apply_override(base: &mut (String, String, Vec<String>, Vec<String>, Vec<String>), cfg: &LspServerConfig) {
    if !cfg.command.trim().is_empty() {
        base.1 = cfg.command.trim().to_string();
    }
    if !cfg.args.is_empty() {
        base.2 = cfg.args.clone();
    }
    if !cfg.language_id.trim().is_empty() {
        base.0 = cfg.language_id.trim().to_string();
    }
    if !cfg.root_markers.is_empty() {
        base.4 = cfg.root_markers.clone();
    }
}

/// Resolve the language server spec for a file. Does not check binary exists.
fn resolve_spec(path: &Path, config: &LspConfig) -> Option<ResolvedServer> {
    let ext = extension_of(path)?;
    let mut chosen: Option<(String, String, Vec<String>, Vec<String>, Vec<String>)> = None;

    if let Some(builtin) = BUILTIN_SERVERS
        .iter()
        .find(|server| server.extensions.iter().any(|e| *e == ext))
    {
        let mut spec = (
            builtin.id.to_string(),
            builtin.command.to_string(),
            builtin.args.iter().map(|s| s.to_string()).collect(),
            builtin.extensions.iter().map(|s| s.to_string()).collect(),
            builtin.root_markers.iter().map(|s| s.to_string()).collect(),
        );
        if let Some(cfg) = config.servers.get(builtin.id) {
            apply_override(&mut spec, cfg);
        }
        chosen = Some(spec);
    }

    // Explicit custom servers with matching extensions take precedence.
    if let Some((id, cfg)) = config
        .servers
        .iter()
        .find(|(_, cfg)| extension_matches(&cfg.extensions, &ext) && !cfg.command.trim().is_empty())
    {
        let language_id = if !cfg.language_id.trim().is_empty() {
            cfg.language_id.trim().to_string()
        } else {
            id.to_ascii_lowercase()
        };
        chosen = Some((
            language_id,
            cfg.command.trim().to_string(),
            cfg.args.clone(),
            cfg.extensions.clone(),
            if cfg.root_markers.is_empty() {
                vec![".git".to_string()]
            } else {
                cfg.root_markers.clone()
            },
        ));
    }

    let (language_id, command, args, _extensions, root_markers) = chosen?;
    let markers: Vec<&str> = root_markers.iter().map(String::as_str).collect();
    let root = find_root(path, &markers);
    let root_uri = path_to_uri(&root);
    Some(ResolvedServer {
        language_id,
        command,
        args,
        root,
        root_uri,
    })
}

fn command_available(command: &str) -> bool {
    let command = command.trim();
    if command.is_empty() {
        return false;
    }
    let path = Path::new(command);
    if path.components().count() > 1 {
        return path.is_file();
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| {
        let candidate = dir.join(command);
        candidate.is_file()
    })
}

/// Human-readable reason no server can serve `path`, used by the `lsp` tool.
pub(crate) fn unavailable_reason(path: &Path, config: &LspConfig) -> String {
    if !config.enabled {
        return "LSP integration is disabled ([lsp] enabled = false in config.toml)."
            .to_string();
    }
    match resolve_spec(path, config) {
        None => format!(
            "No language server is configured for {} files. Built-in support: rust (rust-analyzer), typescript/javascript (typescript-language-server), python (pyright-langserver), go (gopls), c/c++ (clangd). Add [lsp.servers.<id>] with command, args, and extensions to config.toml for other languages.",
            extension_of(path).unwrap_or_else(|| "unknown".to_string())
        ),
        Some(spec) if !command_available(&spec.command) => format!(
            "Language server '{}' for {} was not found on PATH. Install it or override [lsp.servers.{}].command in config.toml.",
            spec.command, spec.language_id, spec.language_id
        ),
        Some(_) => "The language server is unavailable right now.".to_string(),
    }
}

/// Convert an absolute path to a `file://` URI with percent-escaping.
fn path_to_uri(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut out = String::from("file://");
    if !text.starts_with('/') {
        out.push('/');
    }
    for &byte in text.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(value) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Convert a `file://` URI from the server back to a path.
fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = percent_decode(rest);
    // Windows drive URIs like file:///C:/...
    #[cfg(windows)]
    {
        let trimmed = decoded.strip_prefix('/').unwrap_or(&decoded);
        if trimmed.as_bytes().get(1) == Some(&b':') {
            return Some(PathBuf::from(trimmed));
        }
    }
    Some(PathBuf::from(decoded))
}

struct LspManager {
    servers: StdMutex<HashMap<String, Arc<LspServer>>>,
    weak: StdMutex<Vec<Weak<LspServer>>>,
    spawn_lock: AsyncMutex<()>,
    reaper_started: AtomicBool,
}

impl Default for LspManager {
    fn default() -> Self {
        Self {
            servers: StdMutex::new(HashMap::new()),
            weak: StdMutex::new(Vec::new()),
            spawn_lock: AsyncMutex::new(()),
            reaper_started: AtomicBool::new(false),
        }
    }
}

fn manager() -> &'static LspManager {
    static MANAGER: OnceLock<LspManager> = OnceLock::new();
    MANAGER.get_or_init(LspManager::default)
}

struct LspServer {
    root: PathBuf,
    root_uri: String,
    language_id: String,
    server_name: String,
    writer: Arc<AsyncMutex<ChildStdin>>,
    sync_lock: AsyncMutex<()>,
    write_timeout: Duration,
    child: AsyncMutex<Child>,
    next_id: AtomicI64,
    pending: StdMutex<HashMap<i64, oneshot::Sender<Result<Value, String>>>>,
    diagnostics: StdMutex<HashMap<PathBuf, Vec<LspDiagnostic>>>,
    diagnostic_versions: StdMutex<HashMap<PathBuf, u64>>,
    opened: StdMutex<HashMap<PathBuf, i64>>,
    alive: AtomicBool,
    last_used: StdMutex<Instant>,
}

impl LspServer {
    fn touch(&self) {
        if let Ok(mut last) = self.last_used.lock() {
            *last = Instant::now();
        }
    }

    fn workspace_name(&self) -> String {
        self.root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("workspace")
            .to_string()
    }

    async fn write(&self, message: &Value) -> Result<()> {
        let body = serde_json::to_vec(message)?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        // A server that stops reading stdin must not deadlock a caller on the
        // pipe write before the request timeout can apply to the response.
        let timeout = self.write_timeout;
        tokio::time::timeout(timeout, async {
            let mut writer = self.writer.lock().await;
            writer.write_all(header.as_bytes()).await?;
            writer.write_all(&body).await?;
            writer.flush().await?;
            Ok::<(), std::io::Error>(())
        })
        .await
        .map_err(|_| {
            anyhow!(
                "timed out after {}ms writing to language server '{}'",
                timeout.as_millis(),
                self.server_name
            )
        })?
        .map_err(Into::into)
    }

    async fn notify(&self, method: &str, params: Value) -> Result<()> {
        self.touch();
        self.write(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await
    }

    async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        if !self.alive.load(Ordering::SeqCst) {
            bail!("language server '{}' is not running", self.server_name);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        self.touch();
        if let Err(error) = self
            .write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await
        {
            self.pending.lock().unwrap().remove(&id);
            self.alive.store(false, Ordering::SeqCst);
            return Err(error.context(format!(
                "failed to send {} to language server '{}'",
                method, self.server_name
            )));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(error))) => bail!("language server {} error: {}", method, error),
            Ok(Err(_)) => bail!("language server response channel closed for {}", method),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                bail!(
                    "language server {} timed out after {}ms",
                    method,
                    timeout.as_millis()
                )
            }
        }
    }

    async fn kill(&self) {
        if !self.alive.swap(false, Ordering::SeqCst) {
            return;
        }
        {
            let mut pending = self.pending.lock().unwrap();
            for (_, tx) in pending.drain() {
                let _ = tx.send(Err("language server stopped".to_string()));
            }
        }
        let mut child = self.child.lock().await;
        let _ = child.start_kill();
        let _ = child.wait().await;
    }

    async fn handle_incoming(&self, message: Value) {
        let Some(object) = message.as_object() else {
            return;
        };
        if let Some(method) = object.get("method").and_then(Value::as_str) {
            if let Some(id) = object.get("id").cloned() {
                // Server-to-client request. Reply with a minimal useful result
                // so servers that block on configuration never hang.
                let result = match method {
                    "workspace/configuration" => {
                        let count = object
                            .get("params")
                            .and_then(|params| params.get("items"))
                            .and_then(Value::as_array)
                            .map(Vec::len)
                            .unwrap_or(0);
                        Value::Array(vec![Value::Null; count])
                    }
                    "workspace/workspaceFolders" => {
                        json!([{"uri": self.root_uri, "name": self.workspace_name()}])
                    }
                    _ => Value::Null,
                };
                let _ = self
                    .write(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
                    .await;
            } else if method == "textDocument/publishDiagnostics" {
                if let Some(params) = object.get("params")
                    && let Some((path, diagnostics)) = parse_publish_diagnostics(params)
                {
                    let path = std::fs::canonicalize(&path).unwrap_or(path);
                    self.diagnostics
                        .lock()
                        .unwrap()
                        .insert(path.clone(), diagnostics);
                    let mut versions = self.diagnostic_versions.lock().unwrap();
                    *versions.entry(path).or_insert(0) += 1;
                }
            }
            return;
        }
        if let Some(id) = object.get("id").and_then(Value::as_i64) {
            let sender = self.pending.lock().unwrap().remove(&id);
            if let Some(tx) = sender {
                let outcome = if let Some(error) = object.get("error") {
                    Err(error
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| error.to_string()))
                } else {
                    Ok(object.get("result").cloned().unwrap_or(Value::Null))
                };
                let _ = tx.send(outcome);
            }
        }
    }

    fn diagnostic_version(&self, path: &Path) -> u64 {
        self.diagnostic_versions
            .lock()
            .unwrap()
            .get(path)
            .copied()
            .unwrap_or(0)
    }

    fn cached_diagnostics(&self, path: &Path) -> Vec<LspDiagnostic> {
        self.diagnostics
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .unwrap_or_default()
    }

    /// Open the document or push the current buffer, then prompt a save so the
    /// server re-publishes diagnostics.
    async fn sync_file(&self, path: &Path) -> Result<()> {
        // Serialize reads, version bumps and notifications so parallel callers
        // cannot send an older text last or a didChange before its didOpen.
        let _sync = self.sync_lock.lock().await;
        let text = tokio::fs::read_to_string(path)
            .await
            .with_context(|| format!("cannot read {} for LSP sync", path.display()))?;
        let uri = path_to_uri(path);
        let existing = {
            let mut opened = self.opened.lock().unwrap();
            let existing = opened.get(path).copied();
            if let Some(version) = existing {
                opened.insert(path.to_path_buf(), version + 1);
            } else {
                opened.insert(path.to_path_buf(), 1);
            }
            existing
        };
        if let Some(version) = existing {
            let next = version + 1;
            self.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": {"uri": uri, "version": next},
                    "contentChanges": [{"text": text}]
                }),
            )
            .await?;
        } else {
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": self.language_id,
                        "version": 1,
                        "text": text
                    }
                }),
            )
            .await?;
        }
        self.notify("textDocument/didSave", json!({"textDocument": {"uri": uri}}))
            .await?;
        Ok(())
    }

    async fn wait_fresh(&self, path: &Path, token: u64, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        loop {
            if self.diagnostic_version(path) > token {
                return true;
            }
            if !self.alive.load(Ordering::SeqCst) || Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }
}

async fn reader_loop(
    server: Weak<LspServer>,
    mut reader: BufReader<tokio::process::ChildStdout>,
) {
    loop {
        match read_message(&mut reader).await {
            Ok(Some(message)) => {
                let Some(server) = server.upgrade() else {
                    break;
                };
                server.handle_incoming(message).await;
            }
            Ok(None) => break,
            Err(error) => {
                if let Some(server) = server.upgrade()
                    && server.alive.load(Ordering::SeqCst)
                {
                    crate::logging::warn(&format!(
                        "[lsp] {} read error: {}",
                        server.server_name, error
                    ));
                }
                break;
            }
        }
    }
    if let Some(server) = server.upgrade() {
        if server.alive.swap(false, Ordering::SeqCst) {
            for (_, tx) in server.pending.lock().unwrap().drain() {
                let _ = tx.send(Err("language server exited".to_string()));
            }
        }
    }
}

async fn read_message<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).await?;
        if read == 0 {
            return Ok(None);
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some(value) = trimmed.strip_prefix("Content-Length:") {
            content_length = value.trim().parse::<usize>().ok();
        }
    }
    let Some(length) = content_length else {
        bail!("LSP frame without Content-Length");
    };
    if length > 32 * 1024 * 1024 {
        bail!("LSP frame too large ({length} bytes)");
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).await?;
    Ok(Some(serde_json::from_slice(&body)?))
}

fn parse_diagnostic(value: &Value) -> Option<LspDiagnostic> {
    let range = value.get("range")?;
    let start = range.get("start")?;
    let end = range.get("end").unwrap_or(start);
    let line = start.get("line")?.as_u64()? as u32 + 1;
    let column = start.get("character")?.as_u64()? as u32 + 1;
    let end_line = end.get("line").and_then(Value::as_u64).unwrap_or(0) as u32 + 1;
    let end_column = end
        .get("character")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32
        + 1;
    let message = value.get("message")?.as_str()?.to_string();
    let severity = match value.get("severity").and_then(Value::as_u64).unwrap_or(1) {
        1 => "error",
        2 => "warning",
        3 => "info",
        _ => "hint",
    };
    let source = value
        .get("source")
        .and_then(Value::as_str)
        .map(str::to_string);
    let code = value.get("code").and_then(|code| {
        code.as_str()
            .map(str::to_string)
            .or_else(|| code.as_i64().map(|n| n.to_string()))
            .or_else(|| code.as_u64().map(|n| n.to_string()))
    });
    Some(LspDiagnostic {
        line,
        column,
        end_line,
        end_column,
        severity,
        message,
        source,
        code,
    })
}

fn parse_publish_diagnostics(params: &Value) -> Option<(PathBuf, Vec<LspDiagnostic>)> {
    let uri = params.get("uri")?.as_str()?;
    let path = uri_to_path(uri)?;
    let mut diagnostics: Vec<LspDiagnostic> = params
        .get("diagnostics")?
        .as_array()?
        .iter()
        .filter_map(parse_diagnostic)
        .collect();
    diagnostics.sort_by_key(|diag| (diag.line, diag.column));
    Some((path, diagnostics))
}

async fn spawn_server(spec: &ResolvedServer, config: &LspConfig) -> Result<Arc<LspServer>> {
    let timeout = Duration::from_millis(config.request_timeout_ms.max(100));
    let mut command = Command::new(&spec.command);
    command
        .args(&spec.args)
        .current_dir(&spec.root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(false);
    let mut child = command.spawn().with_context(|| {
        format!(
            "failed to start language server '{}' in {}",
            spec.command,
            spec.root.display()
        )
    })?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("language server '{}' has no stdin", spec.command))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("language server '{}' has no stdout", spec.command))?;
    let server = Arc::new(LspServer {
        root: spec.root.clone(),
        root_uri: spec.root_uri.clone(),
        language_id: spec.language_id.clone(),
        server_name: spec.command.clone(),
        writer: Arc::new(AsyncMutex::new(stdin)),
        sync_lock: AsyncMutex::new(()),
        write_timeout: timeout,
        child: AsyncMutex::new(child),
        next_id: AtomicI64::new(1),
        pending: StdMutex::new(HashMap::new()),
        diagnostics: StdMutex::new(HashMap::new()),
        diagnostic_versions: StdMutex::new(HashMap::new()),
        opened: StdMutex::new(HashMap::new()),
        alive: AtomicBool::new(true),
        last_used: StdMutex::new(Instant::now()),
    });
    let weak = Arc::downgrade(&server);
    tokio::spawn(async move {
        reader_loop(weak, BufReader::new(stdout)).await;
    });
    let init_params = json!({
        "processId": std::process::id(),
        "clientInfo": {"name": "jcode"},
        "rootUri": spec.root_uri,
        "rootPath": spec.root,
        "workspaceFolders": [{
            "uri": spec.root_uri,
            "name": spec.root.file_name().and_then(|n| n.to_str()).unwrap_or("workspace"),
        }],
        "capabilities": {
            "textDocument": {
                "synchronization": {"didSave": true, "willSave": false, "willSaveWaitUntil": false},
                "publishDiagnostics": {"relatedInformation": false, "versionSupport": false},
                "hover": {"contentFormat": ["markdown", "plaintext"]},
                "definition": {"linkSupport": true},
                "references": {}
            },
            "workspace": {"workspaceFolders": true, "configuration": true}
        }
    });
    if let Err(error) = server.request("initialize", init_params, timeout).await {
        server.kill().await;
        return Err(error.context(format!(
            "language server '{}' failed to initialize",
            spec.command
        )));
    }
    if let Err(error) = server.notify("initialized", json!({})).await {
        server.kill().await;
        return Err(error);
    }
    crate::logging::info(&format!(
        "[lsp] started '{}' for {} at {}",
        spec.command,
        spec.language_id,
        spec.root.display()
    ));
    Ok(server)
}

fn ensure_reaper(m: &'static LspManager) {
    if m.reaper_started
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    tokio::spawn(async {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            reap_idle().await;
        }
    });
}

async fn reap_idle() {
    let idle_timeout = Duration::from_secs(
        crate::config::config()
            .lsp
            .idle_timeout_secs
            .max(1),
    );
    let handles: Vec<Weak<LspServer>> = {
        let weak = manager().weak.lock().unwrap();
        weak.clone()
    };
    for weak in handles {
        let Some(server) = weak.upgrade() else {
            continue;
        };
        let idle_for = server
            .last_used
            .lock()
            .map(|last| last.elapsed())
            .unwrap_or(Duration::ZERO);
        if server.alive.load(Ordering::SeqCst) && idle_for >= idle_timeout {
            crate::logging::info(&format!(
                "[lsp] stopping idle '{}' after {}s",
                server.server_name,
                idle_for.as_secs()
            ));
            server.kill().await;
            let m = manager();
            let mut servers = m.servers.lock().unwrap();
            servers.retain(|_, value| !Arc::ptr_eq(value, &server));
        }
    }
    manager().weak.lock().unwrap().retain(|weak| weak.strong_count() > 0);
}

async fn get_or_spawn(spec: ResolvedServer, config: &LspConfig) -> Result<Arc<LspServer>> {
    let m = manager();
    let key = spec.key();
    let cached = m.servers.lock().unwrap().get(&key).cloned();
    if let Some(server) = cached {
        if server.alive.load(Ordering::SeqCst) {
            server.touch();
            return Ok(server);
        }
        m.servers.lock().unwrap().remove(&key);
    }
    let _guard = m.spawn_lock.lock().await;
    let cached = m.servers.lock().unwrap().get(&key).cloned();
    if let Some(server) = cached {
        if server.alive.load(Ordering::SeqCst) {
            server.touch();
            return Ok(server);
        }
        m.servers.lock().unwrap().remove(&key);
    }
    let server = spawn_server(&spec, config).await?;
    m.servers
        .lock()
        .unwrap()
        .insert(key, server.clone());
    m.weak.lock().unwrap().push(Arc::downgrade(&server));
    ensure_reaper(m);
    Ok(server)
}

async fn lookup_server(path: &Path, config: &LspConfig) -> Result<Option<Arc<LspServer>>> {
    if !config.enabled {
        return Ok(None);
    }
    let Some(spec) = resolve_spec(path, config) else {
        return Ok(None);
    };
    if !command_available(&spec.command) {
        return Ok(None);
    }
    Ok(Some(get_or_spawn(spec, config).await?))
}

async fn canonical_file(path: &Path) -> Result<PathBuf> {
    tokio::fs::canonicalize(path)
        .await
        .with_context(|| format!("cannot resolve {}", path.display()))
}

fn request_timeout(config: &LspConfig) -> Duration {
    Duration::from_millis(config.request_timeout_ms.max(100))
}

/// Query diagnostics for a file, syncing its current contents first.
pub(crate) async fn diagnostics_with_config(
    path: &Path,
    wait: Duration,
    config: &LspConfig,
) -> Result<Option<DiagnosticsResult>> {
    let Some(server) = lookup_server(path, config).await? else {
        return Ok(None);
    };
    let canonical = canonical_file(path).await?;
    let token = server.diagnostic_version(&canonical);
    server.sync_file(&canonical).await?;
    let fresh = server.wait_fresh(&canonical, token, wait).await;
    Ok(Some(DiagnosticsResult {
        diagnostics: server.cached_diagnostics(&canonical),
        fresh,
        server: server.server_name.clone(),
    }))
}

/// Public diagnostics query using the live config (used by the `lsp` tool).
pub(crate) async fn diagnostics(path: &Path, wait: Duration) -> Result<Option<DiagnosticsResult>> {
    let config = crate::config::config().lsp.clone();
    diagnostics_with_config(path, wait, &config).await
}

fn extract_hover_contents(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(extract_hover_contents)
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        Value::Object(object) => {
            if let Some(text) = object.get("value").and_then(Value::as_str) {
                text.to_string()
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

fn truncate_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

fn format_hover(value: &Value) -> String {
    let contents = value.get("contents").unwrap_or(value);
    let text = extract_hover_contents(contents);
    let text = text.trim();
    if text.is_empty() {
        return "No hover information at that position.".to_string();
    }
    truncate_text(text, 4000)
}

fn format_locations(value: &Value, kind: &str) -> String {
    let items: Vec<&Value> = match value {
        Value::Array(items) => items.iter().collect(),
        Value::Object(_) => vec![value],
        _ => Vec::new(),
    };
    let mut seen = std::collections::HashSet::new();
    let mut locations = Vec::new();
    for item in items {
        let uri = item
            .get("uri")
            .or_else(|| item.get("targetUri"))
            .and_then(Value::as_str);
        let Some(uri) = uri else {
            continue;
        };
        let range = item
            .get("range")
            .or_else(|| item.get("targetSelectionRange"))
            .or_else(|| item.get("targetRange"));
        let Some(range) = range else {
            continue;
        };
        let Some(start) = range.get("start") else {
            continue;
        };
        let line = start.get("line").and_then(Value::as_u64).unwrap_or(0) + 1;
        let character = start.get("character").and_then(Value::as_u64).unwrap_or(0) + 1;
        let path = uri_to_path(uri).unwrap_or_else(|| PathBuf::from(uri));
        let display = path.display().to_string();
        let location = format!("{display}:{line}:{character}");
        if seen.insert(location.clone()) {
            locations.push(location);
        }
    }
    if locations.is_empty() {
        return format!("No {kind} found at that position.");
    }
    let total = locations.len();
    let shown: Vec<String> = locations
        .into_iter()
        .take(20)
        .map(|location| format!("- {location}"))
        .collect();
    let mut text = shown.join("\n");
    if total > 20 {
        text.push_str(&format!("\n… and {} more", total - 20));
    }
    text
}

fn symbol_kind_name(kind: u64) -> &'static str {
    match kind {
        1 => "file",
        2 => "module",
        3 => "namespace",
        4 => "package",
        5 => "class",
        6 => "method",
        7 => "property",
        8 => "field",
        9 => "constructor",
        10 => "enum",
        11 => "interface",
        12 => "function",
        13 => "variable",
        14 => "constant",
        15 => "string",
        16 => "number",
        17 => "boolean",
        18 => "array",
        19 => "object",
        20 => "key",
        21 => "null",
        22 => "enum member",
        23 => "struct",
        24 => "event",
        25 => "operator",
        26 => "type parameter",
        _ => "symbol",
    }
}

fn symbol_line(item: &Value, depth: usize, display_path: &str) -> Option<String> {
    let name = item.get("name").and_then(Value::as_str)?;
    let kind = symbol_kind_name(item.get("kind").and_then(Value::as_u64).unwrap_or(0));
    let (uri, start) = if let Some(location) = item.get("location") {
        (
            location.get("uri").and_then(Value::as_str),
            location.get("range").and_then(|range| range.get("start")),
        )
    } else {
        (
            None,
            item.get("selectionRange")
                .or_else(|| item.get("range"))
                .and_then(|range| range.get("start")),
        )
    };
    let Some(start) = start else {
        return None;
    };
    let line = start.get("line").and_then(Value::as_u64).unwrap_or(0) + 1;
    let column = start.get("character").and_then(Value::as_u64).unwrap_or(0) + 1;
    let mut text = format!("{}- {kind} {name}", "  ".repeat(depth));
    if let Some(detail) = item
        .get("detail")
        .and_then(Value::as_str)
        .filter(|detail| !detail.trim().is_empty())
    {
        text.push_str(&format!(" — {}", truncate_text(detail.trim(), 80)));
    }
    if let Some(container) = item
        .get("containerName")
        .and_then(Value::as_str)
        .filter(|container| !container.is_empty())
    {
        text.push_str(&format!(" (in {container})"));
    }
    let path = uri
        .and_then(uri_to_path)
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| display_path.to_string());
    text.push_str(&format!(" [{path}:{line}:{column}]"));
    Some(text)
}

fn collect_symbol_lines(
    items: &[Value],
    depth: usize,
    display_path: &str,
    lines: &mut Vec<String>,
    total: &mut usize,
) {
    for item in items {
        *total += 1;
        if lines.len() < 80
            && let Some(text) = symbol_line(item, depth, display_path)
        {
            lines.push(text);
        }
        if let Some(children) = item
            .get("children")
            .and_then(Value::as_array)
        {
            collect_symbol_lines(children, depth + 1, display_path, lines, total);
        }
    }
}

fn format_symbols(value: &Value, display_path: &str) -> String {
    let items: &[Value] = match value {
        Value::Array(items) => items,
        _ => return "No symbols found.".to_string(),
    };
    let mut lines = Vec::new();
    let mut total = 0usize;
    collect_symbol_lines(items, 0, display_path, &mut lines, &mut total);
    if lines.is_empty() {
        return "No symbols found.".to_string();
    }
    let mut out = lines.join("\n");
    if total > lines.len() {
        out.push_str(&format!("\n… and {} more", total - lines.len()));
    }
    truncate_text(&out, 4000)
}

/// Query document symbols for a file.
pub(crate) async fn symbols_with_config(path: &Path, config: &LspConfig) -> Result<String> {
    let Some(server) = lookup_server(path, config).await? else {
        return Ok(unavailable_reason(path, config));
    };
    let canonical = canonical_file(path).await?;
    server.sync_file(&canonical).await?;
    let uri = path_to_uri(&canonical);
    let result = server
        .request(
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": uri}}),
            request_timeout(config),
        )
        .await?;
    Ok(format_symbols(&result, &canonical.display().to_string()))
}

/// Public document-symbol query using the live config (used by the `lsp` tool).
pub(crate) async fn symbols(path: &Path) -> Result<String> {
    let config = crate::config::config().lsp.clone();
    symbols_with_config(path, &config).await
}

/// Run hover, definition, or references at a 1-based line/column.
pub(crate) async fn position_request_with_config(
    path: &Path,
    line: u32,
    character: u32,
    action: PositionAction,
    config: &LspConfig,
) -> Result<String> {
    let Some(server) = lookup_server(path, config).await? else {
        return Ok(unavailable_reason(path, config));
    };
    let canonical = canonical_file(path).await?;
    server.sync_file(&canonical).await?;
    let uri = path_to_uri(&canonical);
    let position = json!({
        "line": line.saturating_sub(1),
        "character": character.saturating_sub(1)
    });
    let (method, params) = match action {
        PositionAction::Hover => (
            "textDocument/hover",
            json!({"textDocument": {"uri": uri}, "position": position}),
        ),
        PositionAction::Definition => (
            "textDocument/definition",
            json!({"textDocument": {"uri": uri}, "position": position}),
        ),
        PositionAction::References => (
            "textDocument/references",
            json!({
                "textDocument": {"uri": uri},
                "position": position,
                "context": {"includeDeclaration": true}
            }),
        ),
    };
    let result = server.request(method, params, request_timeout(config)).await?;
    Ok(match action {
        PositionAction::Hover => format_hover(&result),
        PositionAction::Definition => format_locations(&result, "definition"),
        PositionAction::References => format_locations(&result, "reference"),
    })
}

/// Public position request using the live config (used by the `lsp` tool).
pub(crate) async fn position_request(
    path: &Path,
    line: u32,
    character: u32,
    action: PositionAction,
) -> Result<String> {
    let config = crate::config::config().lsp.clone();
    position_request_with_config(path, line, character, action, &config).await
}

/// Render a file's diagnostics for model consumption.
pub(crate) fn format_diagnostics(
    display_path: &str,
    result: &DiagnosticsResult,
    include_info: bool,
) -> String {
    let mut lines = Vec::new();
    for diag in &result.diagnostics {
        if !include_info && !diag.is_actionable() {
            continue;
        }
        let mut line = format!(
            "{display_path}:{}:{}: {}",
            diag.line, diag.column, diag.severity
        );
        if let Some(code) = diag.code.as_deref().filter(|code| !code.is_empty()) {
            line.push_str(&format!("[{code}]"));
        }
        line.push_str(": ");
        line.push_str(&truncate_text(&diag.message.replace('\n', " "), 400));
        if let Some(source) = diag.source.as_deref().filter(|source| !source.is_empty()) {
            line.push_str(&format!(" ({source})"));
        }
        lines.push(line);
    }
    if lines.is_empty() {
        let mut out = "No errors or warnings reported.".to_string();
        if !result.fresh {
            out.push_str(&format!(
                "\n(note: diagnostics were not refreshed within the wait window; '{}' may still be indexing)",
                result.server
            ));
        }
        return out;
    }
    let total = lines.len();
    let mut out = lines.into_iter().take(25).collect::<Vec<_>>().join("\n");
    if total > 25 {
        out.push_str(&format!("\n… and {} more", total - 25));
    }
    if !result.fresh {
        out.push_str(&format!(
            "\n(note: diagnostics were not refreshed within the wait window; '{}' may still be indexing)",
            result.server
        ));
    }
    truncate_text(&out, 4000)
}

/// Built-in post-edit feedback appended to edit/write/patch results.
pub(crate) async fn edit_diagnostics_feedback(paths: &[PathBuf]) -> String {
    let config = crate::config::config().lsp.clone();
    edit_diagnostics_feedback_with_config(paths, &config).await
}

pub(crate) async fn edit_diagnostics_feedback_with_config(
    paths: &[PathBuf],
    config: &LspConfig,
) -> String {
    if !config.enabled || !config.post_edit_diagnostics {
        return String::new();
    }
    let wait = Duration::from_millis(config.post_edit_wait_ms);
    let mut seen = std::collections::HashSet::new();
    let mut sections = Vec::new();
    let mut total_chars = 0usize;
    for path in paths {
        let canonical = match std::fs::canonicalize(path) {
            Ok(path) => path,
            Err(_) => continue,
        };
        if !canonical.is_file() || !seen.insert(canonical.clone()) {
            continue;
        }
        let result = match diagnostics_with_config(&canonical, wait, config).await {
            Ok(Some(result)) => result,
            Ok(None) => continue,
            Err(error) => {
                crate::logging::warn(&format!(
                    "[lsp] post-edit diagnostics failed for {}: {}",
                    canonical.display(),
                    error
                ));
                continue;
            }
        };
        if !result.fresh {
            continue;
        }
        let actionable: Vec<&LspDiagnostic> = result
            .diagnostics
            .iter()
            .filter(|diag| diag.is_actionable())
            .collect();
        if actionable.is_empty() {
            continue;
        }
        let mut body = String::new();
        for diag in actionable.iter().take(12) {
            let mut line = format!(
                "{}:{}:{}: {}",
                canonical.display(),
                diag.line,
                diag.column,
                diag.severity
            );
            if let Some(code) = diag.code.as_deref().filter(|code| !code.is_empty()) {
                line.push_str(&format!("[{code}]"));
            }
            line.push_str(": ");
            line.push_str(&truncate_text(&diag.message.replace('\n', " "), 300));
            if let Some(source) = diag.source.as_deref().filter(|source| !source.is_empty()) {
                line.push_str(&format!(" ({source})"));
            }
            body.push_str(&line);
            body.push('\n');
        }
        if actionable.len() > 12 {
            body.push_str(&format!("… and {} more\n", actionable.len() - 12));
        }
        let limit = 3500usize.saturating_sub(total_chars);
        if limit < 200 {
            break;
        }
        let body = truncate_text(body.trim_end(), limit);
        total_chars += body.len();
        sections.push(format!(
            "[lsp diagnostics {}]\n{}\n[/lsp diagnostics]",
            canonical.display(),
            body
        ));
    }
    sections.join("\n\n")
}

#[cfg(test)]
pub(crate) async fn shutdown_all_for_tests() {
    let handles: Vec<Arc<LspServer>> = {
        let m = manager();
        let mut servers = m.servers.lock().unwrap();
        servers.drain().map(|(_, server)| server).collect()
    };
    for server in handles {
        server.kill().await;
    }
    manager().weak.lock().unwrap().clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_round_trips_spaces_and_unicode() {
        for path in [
            PathBuf::from("/tmp/plain.rs"),
            PathBuf::from("/tmp/with space/file.rs"),
            PathBuf::from("/tmp/ünïcode/ファイル.ts"),
        ] {
            let uri = path_to_uri(&path);
            assert!(uri.starts_with("file:///"), "{uri}");
            assert!(!uri.contains(' '), "{uri}");
            assert_eq!(uri_to_path(&uri).unwrap(), path);
        }
        assert_eq!(uri_to_path("http://example.com"), None);
    }

    #[test]
    fn publish_diagnostics_parses_severity_and_code_shapes() {
        let params = json!({
            "uri": "file:///tmp/project/src/main.rs",
            "diagnostics": [
                {
                    "range": {"start": {"line": 9, "character": 4}, "end": {"line": 9, "character": 8}},
                    "severity": 1,
                    "code": "E0308",
                    "source": "rust-analyzer",
                    "message": "mismatched types"
                },
                {
                    "range": {"start": {"line": 2, "character": 0}, "end": {"line": 2, "character": 3}},
                    "severity": 2,
                    "code": 101,
                    "message": "unused variable\nsecond line"
                }
            ]
        });
        let (path, diagnostics) = parse_publish_diagnostics(&params).unwrap();
        assert_eq!(path, PathBuf::from("/tmp/project/src/main.rs"));
        assert_eq!(diagnostics.len(), 2);
        // Sorted by line.
        assert_eq!(diagnostics[0].line, 3);
        assert_eq!(diagnostics[0].severity, "warning");
        assert_eq!(diagnostics[0].code.as_deref(), Some("101"));
        assert_eq!(diagnostics[1].line, 10);
        assert_eq!(diagnostics[1].column, 5);
        assert_eq!(diagnostics[1].severity, "error");
        assert_eq!(diagnostics[1].code.as_deref(), Some("E0308"));
        assert_eq!(diagnostics[1].source.as_deref(), Some("rust-analyzer"));
        assert!(diagnostics.iter().all(|diag| diag.end_line >= diag.line));
    }

    #[test]
    fn resolve_spec_uses_builtins_overrides_and_custom_extensions() {
        let config = LspConfig::default();
        let rust = resolve_spec(Path::new("/tmp/proj/src/lib.rs"), &config).unwrap();
        assert_eq!(rust.language_id, "rust");
        assert_eq!(rust.command, "rust-analyzer");
        assert!(resolve_spec(Path::new("/tmp/proj/README.md"), &config).is_none());

        let mut config = LspConfig::default();
        config.servers.insert(
            "rust".into(),
            LspServerConfig {
                command: "/opt/custom-ra".into(),
                args: vec!["--stdio".into()],
                ..Default::default()
            },
        );
        let rust = resolve_spec(Path::new("/tmp/proj/src/lib.rs"), &config).unwrap();
        assert_eq!(rust.command, "/opt/custom-ra");
        assert_eq!(rust.args, vec!["--stdio".to_string()]);

        config.servers.insert(
            "elixir".into(),
            LspServerConfig {
                command: "elixir-ls".into(),
                args: vec![],
                extensions: vec!["ex".into(), "exs".into()],
                language_id: "elixir".into(),
                root_markers: vec!["mix.exs".into()],
            },
        );
        let ex = resolve_spec(Path::new("/tmp/proj/lib/a.ex"), &config).unwrap();
        assert_eq!(ex.language_id, "elixir");
        assert_eq!(ex.command, "elixir-ls");
    }

    #[test]
    fn format_hover_and_locations_handle_shapes() {
        assert_eq!(format_hover(&json!(null)), "No hover information at that position.");
        assert_eq!(
            format_hover(&json!({"contents": {"kind": "markdown", "value": "fn main()"}})),
            "fn main()"
        );
        assert_eq!(
            format_hover(&json!({"contents": ["first", {"value": "second"}]})),
            "first\n\nsecond"
        );
        assert_eq!(
            format_locations(&json!(null), "definition"),
            "No definition found at that position."
        );
        let locations = json!([
            {"uri": "file:///tmp/a.rs", "range": {"start": {"line": 1, "character": 2}, "end": {}}},
            {"targetUri": "file:///tmp/b.rs", "targetSelectionRange": {"start": {"line": 0, "character": 0}}},
            {"uri": "file:///tmp/a.rs", "range": {"start": {"line": 1, "character": 2}, "end": {}}}
        ]);
        assert_eq!(
            format_locations(&locations, "definition"),
            "- /tmp/a.rs:2:3\n- /tmp/b.rs:1:1"
        );
    }

    #[test]
    fn format_diagnostics_filters_info_and_marks_stale() {
        let result = DiagnosticsResult {
            diagnostics: vec![
                LspDiagnostic {
                    line: 1,
                    column: 1,
                    end_line: 1,
                    end_column: 2,
                    severity: "error",
                    message: "broken".into(),
                    source: Some("ra".into()),
                    code: Some("E1".into()),
                },
                LspDiagnostic {
                    line: 2,
                    column: 1,
                    end_line: 2,
                    end_column: 2,
                    severity: "hint",
                    message: "consider".into(),
                    source: None,
                    code: None,
                },
            ],
            fresh: false,
            server: "rust-analyzer".into(),
        };
        let output = format_diagnostics("src/lib.rs", &result, false);
        assert!(output.contains("src/lib.rs:1:1: error[E1]: broken (ra)"));
        assert!(!output.contains("consider"));
        assert!(output.contains("not refreshed within the wait window"));
        let all = format_diagnostics("src/lib.rs", &result, true);
        assert!(all.contains("hint: consider"));
    }

    #[test]
    fn format_diagnostics_stale_empty_result_is_not_reported_clean() {
        let stale = DiagnosticsResult {
            diagnostics: Vec::new(),
            fresh: false,
            server: "rust-analyzer".into(),
        };
        let output = format_diagnostics("src/lib.rs", &stale, false);
        assert!(output.contains("No errors or warnings reported."));
        assert!(
            output.contains("not refreshed within the wait window"),
            "an unfinished check must not look clean: {output}"
        );

        let fresh = DiagnosticsResult {
            diagnostics: Vec::new(),
            fresh: true,
            server: "rust-analyzer".into(),
        };
        assert_eq!(
            format_diagnostics("src/lib.rs", &fresh, false),
            "No errors or warnings reported."
        );
    }

    #[test]
    fn idle_root_finds_markers_and_falls_back_to_parent() {
        let temp = tempfile::tempdir().unwrap();
        let nested = temp.path().join("workspace/member/src");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(temp.path().join("workspace/member/Cargo.toml"), "").unwrap();
        let file = nested.join("lib.rs");
        std::fs::write(&file, "").unwrap();
        let root = find_root(&file, &["Cargo.toml"]);
        assert_eq!(
            root,
            std::fs::canonicalize(temp.path().join("workspace/member")).unwrap()
        );
    }

    #[test]
    fn format_symbols_handles_document_and_information_shapes() {
        let doc = json!([{
            "name": "main",
            "kind": 12,
            "range": {"start": {"line": 9, "character": 0}},
            "selectionRange": {"start": {"line": 9, "character": 3}},
            "children": [{
                "name": "Helper",
                "kind": 23,
                "detail": "struct Helper",
                "selectionRange": {"start": {"line": 12, "character": 6}}
            }]
        }]);
        let out = format_symbols(&doc, "src/main.rs");
        assert!(out.contains("- function main [src/main.rs:10:4]"), "{out}");
        assert!(
            out.contains("  - struct Helper — struct Helper [src/main.rs:13:7]"),
            "{out}"
        );

        let info = json!([{
            "name": "foo",
            "kind": 6,
            "containerName": "Foo",
            "location": {"uri": "file:///tmp/a.rs", "range": {"start": {"line": 0, "character": 0}}}
        }]);
        let out = format_symbols(&info, "ignored");
        assert!(
            out.contains("- method foo (in Foo) [/tmp/a.rs:1:1]"),
            "{out}"
        );
        assert_eq!(format_symbols(&json!([]), "x"), "No symbols found.");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mock_server_round_trip_diagnostics_navigation_and_server_requests() {
        if !command_available("python3") {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join(".mockroot"), "").unwrap();
        let marker = root.join("config-response.txt");
        let script = root.join("mock_lsp.py");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, sys

marker = sys.argv[1]

def read_msg():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        key, _, value = line.partition(b":")
        headers[key.strip().lower()] = value.strip()
    length = int(headers[b"content-length"])
    return json.loads(sys.stdin.buffer.read(length))

def send(obj):
    body = json.dumps(obj).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body))
    sys.stdout.buffer.write(body)
    sys.stdout.buffer.flush()

def publish(uri, text):
    diags = []
    if "bad" in text:
        diags = [{
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}},
            "severity": 1, "code": "MOCK1", "source": "mock-ls",
            "message": "mock error for bad content"
        }]
    send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
          "params": {"uri": uri, "diagnostics": diags}})

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": msg["id"], "result": {
            "capabilities": {"hoverProvider": True, "definitionProvider": True, "referencesProvider": True}
        }})
    elif method == "initialized":
        send({"jsonrpc": "2.0", "id": 900, "method": "workspace/configuration",
              "params": {"items": [{}, {}]}})
    elif method == "textDocument/didOpen":
        doc = msg["params"]["textDocument"]
        publish(doc["uri"], doc["text"])
    elif method == "textDocument/didChange":
        uri = msg["params"]["textDocument"]["uri"]
        text = msg["params"]["contentChanges"][0]["text"]
        publish(uri, text)
    elif method == "textDocument/hover":
        send({"jsonrpc": "2.0", "id": msg["id"], "result":
              {"contents": {"kind": "markdown", "value": "mock hover doc"}}})
    elif method == "textDocument/definition":
        send({"jsonrpc": "2.0", "id": msg["id"], "result": [{
            "uri": "file:///tmp/def.rs",
            "range": {"start": {"line": 2, "character": 3}, "end": {"line": 2, "character": 4}}
        }]})
    elif method == "textDocument/references":
        send({"jsonrpc": "2.0", "id": msg["id"], "result": []})
    elif method == "textDocument/documentSymbol":
        send({"jsonrpc": "2.0", "id": msg["id"], "result": [{
            "name": "mockFn", "kind": 12,
            "location": {"uri": "file:///tmp/mock.rs",
                         "range": {"start": {"line": 0, "character": 0}}}
        }]})
    elif "id" in msg and msg["id"] == 900:
        with open(marker, "w") as fh:
            fh.write("config-response:" + json.dumps(msg.get("result")))
    elif "id" in msg:
        send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
"#,
        )
        .unwrap();
        let file = root.join("sample.mocklsp");
        std::fs::write(&file, "bad").unwrap();

        let mut config = LspConfig::default();
        config.request_timeout_ms = 5_000;
        config.post_edit_wait_ms = 3_000;
        config.servers.insert(
            "mocklsp".into(),
            LspServerConfig {
                command: "python3".into(),
                args: vec![
                    script.to_string_lossy().into_owned(),
                    marker.to_string_lossy().into_owned(),
                ],
                extensions: vec![".mocklsp".into()],
                language_id: "mocklsp".into(),
                root_markers: vec![".mockroot".into()],
            },
        );

        let result = diagnostics_with_config(&file, Duration::from_secs(5), &config)
            .await
            .unwrap()
            .expect("mock server diagnostics");
        assert!(result.fresh, "expected a fresh publish");
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].severity, "error");
        assert_eq!(result.diagnostics[0].code.as_deref(), Some("MOCK1"));
        assert_eq!(result.diagnostics[0].line, 1);
        assert_eq!(result.diagnostics[0].column, 1);

        // The client must answer server-to-client workspace/configuration so
        // real servers do not block waiting for client capabilities.
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut marker_text = String::new();
        while Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(&marker) {
                marker_text = text;
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert_eq!(marker_text, "config-response:[null, null]");

        // Edits are pushed with didChange and fresh diagnostics replace old ones.
        std::fs::write(&file, "good").unwrap();
        let result = diagnostics_with_config(&file, Duration::from_secs(5), &config)
            .await
            .unwrap()
            .expect("mock server diagnostics after edit");
        assert!(result.fresh);
        assert!(result.diagnostics.is_empty(), "stale diagnostics: {:?}", result.diagnostics);

        let hover = position_request_with_config(
            &file,
            1,
            1,
            PositionAction::Hover,
            &config,
        )
        .await
        .unwrap();
        assert_eq!(hover, "mock hover doc");

        let definition = position_request_with_config(
            &file,
            1,
            1,
            PositionAction::Definition,
            &config,
        )
        .await
        .unwrap();
        assert_eq!(definition, "- /tmp/def.rs:3:4");

        let references = position_request_with_config(
            &file,
            1,
            1,
            PositionAction::References,
            &config,
        )
        .await
        .unwrap();
        assert_eq!(references, "No reference found at that position.");

        let symbols = symbols_with_config(&file, &config).await.unwrap();
        assert!(symbols.contains("function mockFn"), "{symbols}");
        assert!(symbols.contains("/tmp/mock.rs:1:1"), "{symbols}");

        // Post-edit feedback uses only actionable diagnostics and wraps them.
        std::fs::write(&file, "bad again").unwrap();
        let feedback = edit_diagnostics_feedback_with_config(&[file.clone()], &config).await;
        assert!(feedback.contains("[lsp diagnostics"), "{feedback}");
        assert!(feedback.contains("mock error for bad content"), "{feedback}");
        assert!(feedback.contains("MOCK1"), "{feedback}");

        shutdown_all_for_tests().await;
    }
}
