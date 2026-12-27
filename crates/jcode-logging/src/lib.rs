//! Logging infrastructure for jcode
//!
//! Logs to `~/.jcode/logs/jcode-YYYY-MM-DD.log`. Follow that name with `tail -F`.
//! At 16 MiB the next write rotates the file to `jcode-YYYY-MM-DD.1.log`,
//! replacing the previous segment. Both expire after seven days.
//!
//! Supports thread-local context for server, session, provider, and model info.
#![deny(unsafe_code)]

pub mod watchdog;

use chrono::{Local, NaiveDate, NaiveDateTime};
use jcode_core::util::truncate_str;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

static LOGGER: Mutex<Option<Logger>> = Mutex::new(None);
static CLEANUP_STARTED: AtomicBool = AtomicBool::new(false);
static TASK_LOG_CONTEXTS: OnceLock<Mutex<HashMap<String, TaskLogContext>>> = OnceLock::new();
static RATE_LIMITS: OnceLock<Mutex<HashMap<String, RateLimitState>>> = OnceLock::new();

const LOG_SEGMENT_BYTES: u64 = 16 * 1024 * 1024;
const ROTATION_LOCK: &str = ".jcode-log-rotation.lock";
const MAX_RECORD_BYTES: usize = 64 * 1024;
const TRUNCATED: &str = "… [truncated]";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
    Debug,
}

impl LogLevel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
            Self::Debug => "DEBUG",
        }
    }

    fn is_enabled(self) -> bool {
        !matches!(self, Self::Debug) || jcode_env::var("JCODE_TRACE").is_ok()
    }
}

#[derive(Clone, Copy, Debug)]
struct RateLimitState {
    last_emit: Instant,
    suppressed: u64,
}

/// Thread-local logging context
#[derive(Default, Clone)]
pub struct LogContext {
    pub server: Option<String>,
    pub session: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
}

thread_local! {
    static LOG_CONTEXT: RefCell<LogContext> = RefCell::new(LogContext::default());
}

/// Update just the session in the current context
pub fn set_session(session: &str) {
    if with_task_context_mut(|ctx| {
        ctx.session = Some(session.to_string());
    }) {
        return;
    }

    LOG_CONTEXT.with(|c| {
        c.borrow_mut().session = Some(session.to_string());
    });
}

/// Update just the server in the current context
pub fn set_server(server: &str) {
    if with_task_context_mut(|ctx| {
        ctx.server = Some(server.to_string());
    }) {
        return;
    }

    LOG_CONTEXT.with(|c| {
        c.borrow_mut().server = Some(server.to_string());
    });
}

/// Update provider and model in the current context
pub fn set_provider_info(provider: &str, model: &str) {
    if with_task_context_mut(|ctx| {
        ctx.provider = Some(provider.to_string());
        ctx.model = Some(model.to_string());
    }) {
        return;
    }

    LOG_CONTEXT.with(|c| {
        let mut ctx = c.borrow_mut();
        ctx.provider = Some(provider.to_string());
        ctx.model = Some(model.to_string());
    });
}

/// Get the current context as a prefix string
fn context_prefix() -> String {
    with_task_context(context_prefix_for)
        .unwrap_or_else(|| LOG_CONTEXT.with(|c| context_prefix_for(&c.borrow())))
}

fn current_task_id() -> Option<String> {
    tokio::task::try_id().map(|id| id.to_string())
}

fn with_task_context_mut(update: impl FnOnce(&mut LogContext)) -> bool {
    let Some(task_id) = current_task_id() else {
        return false;
    };

    let store = TASK_LOG_CONTEXTS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut contexts) = store.lock() {
        if contexts.len() >= MAX_TASK_LOG_CONTEXTS && !contexts.contains_key(&task_id) {
            evict_stale_task_contexts(&mut contexts);
        }
        let entry = contexts.entry(task_id).or_insert_with(|| TaskLogContext {
            context: LogContext::default(),
            last_used: Instant::now(),
        });
        entry.last_used = Instant::now();
        update(&mut entry.context);
        true
    } else {
        false
    }
}

/// Per-task log contexts are keyed by tokio task id. Task ids are never
/// reused and nothing observes task exit, so every finished turn task used to
/// leave its context behind for the server's lifetime. Bound the map and drop
/// the least recently used half when it fills.
const MAX_TASK_LOG_CONTEXTS: usize = 1024;

struct TaskLogContext {
    context: LogContext,
    last_used: Instant,
}

fn evict_stale_task_contexts(contexts: &mut HashMap<String, TaskLogContext>) {
    let mut ages: Vec<Instant> = contexts.values().map(|entry| entry.last_used).collect();
    ages.sort_unstable();
    let cutoff = ages[ages.len() / 2];
    contexts.retain(|_, entry| entry.last_used > cutoff);
}

fn with_task_context<T>(read: impl FnOnce(&LogContext) -> T) -> Option<T> {
    let task_id = current_task_id()?;
    let store = TASK_LOG_CONTEXTS.get()?;
    let Ok(mut contexts) = store.lock() else {
        // Match the writer's thread-local fallback. Logging a poisoned
        // context lock here would recurse into the same lookup.
        return None;
    };
    let entry = contexts.get_mut(&task_id)?;
    entry.last_used = Instant::now();
    Some(read(&entry.context))
}

/// Snapshot the current logging context for diagnostics that need stable,
/// session-scoped in-memory keys in addition to the rendered log prefix.
pub fn current_context_snapshot() -> LogContext {
    with_task_context(Clone::clone).unwrap_or_else(|| LOG_CONTEXT.with(|c| c.borrow().clone()))
}

fn context_prefix_for(ctx: &LogContext) -> String {
    // Bound the rendered prefix, not the context used as a session key.
    const FIELD_BYTES: usize = 1024;
    let mut parts = Vec::new();

    if let Some(ref server) = ctx.server {
        parts.push(format!("srv:{}", truncate_str(server, FIELD_BYTES)));
    }
    if let Some(ref session) = ctx.session {
        parts.push(format!("ses:{}", truncate_str(session, 20)));
    }
    if let Some(ref provider) = ctx.provider {
        parts.push(format!("prv:{}", truncate_str(provider, FIELD_BYTES)));
    }
    if let Some(ref model) = ctx.model {
        // Just use first part of model name
        let model = truncate_str(model, FIELD_BYTES);
        let short = model.split('-').next().unwrap_or(model);
        parts.push(format!("mod:{}", short));
    }

    if parts.is_empty() {
        String::new()
    } else {
        format!("[{}] ", parts.join("|"))
    }
}

pub struct Logger {
    file: File,
    dir: PathBuf,
    day: NaiveDate,
}

fn log_dir() -> Option<PathBuf> {
    jcode_storage::logs_dir().ok()
}

fn daily_path(dir: &Path, day: NaiveDate) -> PathBuf {
    dir.join(format!("jcode-{day}.log"))
}

// Never follow a symlink or block on a FIFO in place of a log or lock file.
fn check_log_path(path: &Path) -> io::Result<()> {
    match path.symlink_metadata() {
        Ok(meta) if !meta.is_file() => Err(io::Error::other("expected a regular log file")),
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

fn rotation_lock(dir: &Path) -> io::Result<File> {
    let path = dir.join(ROTATION_LOCK);
    check_log_path(&path)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    // LOGGER is held. Don't let a stopped process block the whole application.
    let start = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(fs::TryLockError::WouldBlock) if start.elapsed() < Duration::from_millis(25) => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(err) => return Err(err.into()),
        }
    }
}

impl Logger {
    fn new() -> Option<Self> {
        let log_dir = std::path::absolute(log_dir()?).ok()?;
        jcode_storage::ensure_dir(&log_dir).ok()?;
        Self::open(log_dir, Local::now().date_naive()).ok()
    }

    fn open(dir: PathBuf, day: NaiveDate) -> io::Result<Self> {
        let path = daily_path(&dir, day);
        check_log_path(&path)?;
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self { file, dir, day })
    }

    fn rotate_if_full(&mut self) -> io::Result<()> {
        // Check the actual append handle, not a process-local byte counter.
        // Allow the last record (and concurrent appends) to cross the limit:
        // every stale writer then sees a full handle on its next write.
        if self.file.metadata()?.len() < LOG_SEGMENT_BYTES {
            return Ok(());
        }

        // Lock a stable name only on rollover. A lock on the log itself would
        // protect different inodes in processes spanning several rotations.
        let _lock = rotation_lock(&self.dir)?;
        *self = Self::open(self.dir.clone(), self.day)?;
        if self.file.metadata()?.len() < LOG_SEGMENT_BYTES {
            return Ok(()); // Another process already rotated it.
        }

        let active = daily_path(&self.dir, self.day);
        let backup = active.with_extension("1.log");
        check_log_path(&backup)?;
        // Rename even an oversized legacy log without reading or copying it.
        fs::rename(&active, &backup)?;
        match Self::open(self.dir.clone(), self.day) {
            Ok(next) => *self = next,
            Err(err) => {
                // Restore the old name without overwriting a newly created log.
                fs::hard_link(&backup, &active)?;
                fs::remove_file(&backup)?;
                return Err(err);
            }
        }
        Ok(())
    }

    fn write(&mut self, level: &str, message: &str) {
        self.write_at(Local::now().naive_local(), level, message);
    }

    fn write_at(&mut self, now: NaiveDateTime, level: &str, message: &str) {
        // Keep the startup directory even when a tenant task has a different
        // JCODE_HOME. Only release yesterday's handle after a successful open,
        // so a temporary failure falls back to the old file and retries later.
        if self.day != now.date()
            && let Ok(next) = Self::open(self.dir.clone(), now.date())
        {
            *self = next;
        }
        let timestamp = now.format("%Y-%m-%d %H:%M:%S%.3f");
        let mut line = format!("[{timestamp}] [{level}] {}", context_prefix());
        // Slice the borrowed message before copying any payload into the line.
        let available = MAX_RECORD_BYTES - line.len() - 1;
        if message.len() > available {
            line.push_str(truncate_str(message, available - TRUNCATED.len()));
            line.push_str(TRUNCATED);
        } else {
            line.push_str(message);
        }
        line.push('\n');
        if let Err(err) = self.rotate_if_full() {
            eprintln!("jcode logger rotation failed: {err}");
            return;
        }
        if let Err(err) = self.file.write_all(line.as_bytes()) {
            eprintln!("jcode logger write failed: {err}");
            return;
        }
        if let Err(err) = self.file.flush() {
            eprintln!("jcode logger flush failed: {err}");
        }
    }
}

/// Initialize the logger (call once at startup)
pub fn init() {
    let mut guard = match LOGGER.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if guard.is_none() {
        *guard = Logger::new();
    }
    drop(guard);

    // Prune stale daily log files once per process, off the startup path so
    // disk I/O never blocks launch. cleanup_old_logs is scoped to our own
    // `jcode-*.log` files, so it is safe to run unconditionally.
    // Detect silent hangs in long sessions: without this a freeze leaves the
    // log simply stopping, with no phase or thread-state evidence.
    watchdog::start();

    if !CLEANUP_STARTED.swap(true, Ordering::SeqCst) {
        std::thread::Builder::new()
            .name("jcode-log-cleanup".to_string())
            .spawn(cleanup_old_logs)
            .ok();
    }
}

/// Log an info message
#[expect(
    clippy::collapsible_if,
    reason = "Logger lock + optional logger branching is intentionally straightforward"
)]
pub fn info(message: &str) {
    if let Ok(mut guard) = LOGGER.lock() {
        if let Some(logger) = guard.as_mut() {
            logger.write("INFO", message);
        }
    }
}

/// Log an error message
#[expect(
    clippy::collapsible_if,
    reason = "Logger lock + optional logger branching is intentionally straightforward"
)]
pub fn error(message: &str) {
    if let Ok(mut guard) = LOGGER.lock() {
        if let Some(logger) = guard.as_mut() {
            logger.write("ERROR", message);
        }
    }
}

/// Log a warning message
#[expect(
    clippy::collapsible_if,
    reason = "Logger lock + optional logger branching is intentionally straightforward"
)]
pub fn warn(message: &str) {
    if let Ok(mut guard) = LOGGER.lock() {
        if let Some(logger) = guard.as_mut() {
            logger.write("WARN", message);
        }
    }
}

/// Truncate a value for inclusion in a log line, appending an ellipsis marker
/// with the original length when cut. Char-boundary safe. Use this for
/// payload-bearing values (event debug dumps, request bodies) so a routine
/// warning cannot flood the log with a multi-kilobyte line.
pub fn truncate_for_log(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let truncated: String = value.chars().take(max_chars).collect();
    format!("{}… [{} chars total]", truncated, value.chars().count())
}

/// Log a debug message (only if JCODE_TRACE is set)
#[expect(
    clippy::collapsible_if,
    reason = "Debug logging keeps env gating and logger access explicit"
)]
pub fn debug(message: &str) {
    if jcode_env::var("JCODE_TRACE").is_ok() {
        if let Ok(mut guard) = LOGGER.lock() {
            if let Some(logger) = guard.as_mut() {
                logger.write("DEBUG", message);
            }
        }
    }
}

pub fn event_info<K, V, I>(event_name: &str, fields: I)
where
    K: AsRef<str>,
    V: ToString,
    I: IntoIterator<Item = (K, V)>,
{
    event(LogLevel::Info, event_name, fields);
}

pub fn event_warn<K, V, I>(event_name: &str, fields: I)
where
    K: AsRef<str>,
    V: ToString,
    I: IntoIterator<Item = (K, V)>,
{
    event(LogLevel::Warn, event_name, fields);
}

pub fn event_error<K, V, I>(event_name: &str, fields: I)
where
    K: AsRef<str>,
    V: ToString,
    I: IntoIterator<Item = (K, V)>,
{
    event(LogLevel::Error, event_name, fields);
}

pub fn event_debug<K, V, I>(event_name: &str, fields: I)
where
    K: AsRef<str>,
    V: ToString,
    I: IntoIterator<Item = (K, V)>,
{
    event(LogLevel::Debug, event_name, fields);
}

pub fn event<K, V, I>(level: LogLevel, event: &str, fields: I)
where
    K: AsRef<str>,
    V: ToString,
    I: IntoIterator<Item = (K, V)>,
{
    if !level.is_enabled() {
        return;
    }
    write_level(level, &format_structured_event(event, fields));
}

pub fn event_rate_limited<K, V, I>(
    level: LogLevel,
    rate_key: &str,
    min_interval: Duration,
    event: &str,
    fields: I,
) where
    K: AsRef<str>,
    V: ToString,
    I: IntoIterator<Item = (K, V)>,
{
    if !level.is_enabled() {
        return;
    }

    let now = Instant::now();
    let store = RATE_LIMITS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut suppressed = 0;
    let should_emit = match store.lock() {
        Ok(mut guard) => match guard.get_mut(rate_key) {
            Some(state) if now.duration_since(state.last_emit) < min_interval => {
                state.suppressed = state.suppressed.saturating_add(1);
                false
            }
            Some(state) => {
                suppressed = state.suppressed;
                state.suppressed = 0;
                state.last_emit = now;
                true
            }
            None => {
                guard.insert(
                    rate_key.to_string(),
                    RateLimitState {
                        last_emit: now,
                        suppressed: 0,
                    },
                );
                true
            }
        },
        Err(_) => true,
    };

    if !should_emit {
        return;
    }

    let mut fields: Vec<(String, String)> = fields
        .into_iter()
        .map(|(key, value)| (key.as_ref().to_string(), value.to_string()))
        .collect();
    if suppressed > 0 {
        fields.push(("suppressed".to_string(), suppressed.to_string()));
    }
    write_level(level, &format_structured_event(event, fields));
}

fn write_level(level: LogLevel, message: &str) {
    if let Ok(mut guard) = LOGGER.lock()
        && let Some(logger) = guard.as_mut()
    {
        logger.write(level.as_str(), message);
    }
}

fn format_structured_event<K, V, I>(event: &str, fields: I) -> String
where
    K: AsRef<str>,
    V: ToString,
    I: IntoIterator<Item = (K, V)>,
{
    let event = sanitize_log_value(event);
    let mut ordered = BTreeMap::new();
    for (key, value) in fields {
        let raw_key = key.as_ref();
        let key = sanitize_log_key(raw_key);
        let value = redact_auth_field(raw_key, &value.to_string());
        ordered.insert(key, value);
    }

    if structured_json_enabled() {
        let mut object = serde_json::Map::new();
        object.insert("event".to_string(), serde_json::Value::String(event));
        for (key, value) in ordered {
            object.insert(key, serde_json::Value::String(value));
        }
        return format!("EVENT_JSON {}", serde_json::Value::Object(object));
    }

    let mut parts = Vec::with_capacity(ordered.len() + 1);
    parts.push(format!("event={}", format_log_field_value(&event)));
    parts.extend(
        ordered
            .into_iter()
            .map(|(key, value)| format!("{}={}", key, format_log_field_value(&value))),
    );
    format!("EVENT {}", parts.join(" "))
}

fn structured_json_enabled() -> bool {
    matches!(
        jcode_env::var("JCODE_LOG_JSON").as_deref(),
        Ok("1" | "true" | "TRUE" | "yes" | "YES")
    )
}

fn sanitize_log_key(key: &str) -> String {
    let sanitized: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "field".to_string()
    } else {
        truncate(&sanitized, 80)
    }
}

fn format_log_field_value(value: &str) -> String {
    if value.is_empty()
        || value
            .chars()
            .any(|c| c.is_whitespace() || c == '=' || c == '"' || c == '\'')
    {
        serde_json::to_string(value).unwrap_or_else(|_| "\"<unserializable>\"".to_string())
    } else {
        value.to_string()
    }
}

/// Log a structured auth event with conservative redaction.
///
/// Callers should pass only non-secret metadata. This function still redacts any
/// field whose key looks credential-like so accidental tokens/keys do not land in
/// logs.
pub fn auth_event(event: &str, provider: &str, fields: &[(&str, &str)]) {
    let mut parts = vec![
        format!("event={}", sanitize_log_value(event)),
        format!("provider={}", sanitize_log_value(provider)),
    ];
    for (key, value) in fields {
        parts.push(format!(
            "{}={}",
            sanitize_log_value(key),
            redact_auth_field(key, value)
        ));
    }
    let msg = format!("AUTH {}", parts.join(" "));
    if let Ok(mut guard) = LOGGER.lock()
        && let Some(logger) = guard.as_mut()
    {
        logger.write("AUTH", &msg);
    }
}

/// Log a tool call
#[expect(
    clippy::collapsible_if,
    reason = "Logger lock + optional logger branching is intentionally straightforward"
)]
pub fn tool_call(name: &str, input: &str, output: &str) {
    let msg = format!(
        "TOOL[{}] input={} output={}",
        truncate_str(name, MAX_RECORD_BYTES),
        truncate(input, 200),
        truncate(output, 500)
    );
    if let Ok(mut guard) = LOGGER.lock() {
        if let Some(logger) = guard.as_mut() {
            logger.write("TOOL", &msg);
        }
    }
}

/// Log a crash/panic for auto-debug
#[expect(
    clippy::collapsible_if,
    reason = "Logger lock + optional logger branching is intentionally straightforward"
)]
pub fn crash(error: &str, context: &str) {
    let msg = format!(
        "CRASH: {} | Context: {}",
        truncate_str(error, MAX_RECORD_BYTES),
        truncate_str(context, MAX_RECORD_BYTES)
    );
    if let Ok(mut guard) = LOGGER.lock() {
        if let Some(logger) = guard.as_mut() {
            logger.write("CRASH", &msg);
        }
    }
}

/// Get the session ID from the current logging context (thread-local or task-local).
pub fn current_session() -> Option<String> {
    with_task_context(|ctx| ctx.session.clone())
        .unwrap_or_else(|| LOG_CONTEXT.with(|c| c.borrow().session.clone()))
}

/// Get path to today's log file
pub fn log_path() -> Option<PathBuf> {
    Some(daily_path(&log_dir()?, Local::now().date_naive()))
}

/// Remove daily `jcode-*.log` / `jcode-desktop-*.log` files, including size
/// backups and compacted logs, older than 7 days.
///
/// Scoped deliberately to the date-stamped log files this logger produces. The
/// log directory also holds non-log data (e.g. `memory/`, `memory-events-*.jsonl`)
/// that must NOT be touched here, so we never blanket-delete by mtime.
pub fn cleanup_old_logs() {
    if let Some(log_dir) = log_dir() {
        cleanup_old_logs_in(&log_dir, Local::now());
    }
}

/// Core of [`cleanup_old_logs`], parameterized on the directory and "now" so it
/// can be unit-tested without touching the real log directory or process env.
fn cleanup_old_logs_in(log_dir: &std::path::Path, now: chrono::DateTime<Local>) {
    let Ok(entries) = fs::read_dir(log_dir) else {
        return;
    };
    let cutoff = now - chrono::Duration::days(7);
    for entry in entries.flatten() {
        // Only consider our own date-stamped log files.
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let is_jcode_log = (name.starts_with("jcode-") || name.starts_with("jcode-desktop-"))
            && name.ends_with(".log");
        if !is_jcode_log {
            continue;
        }

        if let Ok(metadata) = entry.metadata()
            && metadata.is_file()
            && let Ok(modified) = metadata.modified()
        {
            let modified: chrono::DateTime<Local> = modified.into();
            if modified < cutoff
                && let Err(err) = fs::remove_file(entry.path())
            {
                eprintln!("jcode logger cleanup failed: {err}");
            }
        }
    }
}

fn truncate(s: &str, max_len: usize) -> String {
    if s.len() > max_len {
        format!("{}...", truncate_str(s, max_len))
    } else {
        s.to_string()
    }
}

fn redact_auth_field(key: &str, value: &str) -> String {
    let key = key.to_ascii_lowercase();
    if key.contains("token")
        || key.contains("secret")
        || key.contains("key")
        || key.contains("credential")
        || key.contains("callback")
        || key.contains("authorization")
        || key.contains("auth_code")
        || key.contains("oauth_code")
        || key.contains("code_verifier")
        || key.contains("code_challenge")
    {
        return "<redacted>".to_string();
    }
    sanitize_log_value(value)
}

fn sanitize_log_value(value: &str) -> String {
    let value = value.replace(['\n', '\r', '\t'], " ");
    let value = redact_url_queries(&value);
    truncate(&value, 160)
}

fn redact_url_queries(value: &str) -> String {
    value
        .split(' ')
        .map(|word| {
            if (word.starts_with("http://") || word.starts_with("https://")) && word.contains('?') {
                let (base, _) = word.split_once('?').unwrap_or((word, ""));
                format!("{}?<redacted>", base)
            } else {
                word.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicting_task_contexts_keeps_most_recent_half() {
        let base = Instant::now();
        let mut contexts: HashMap<String, TaskLogContext> = (0..10)
            .map(|i| {
                (
                    i.to_string(),
                    TaskLogContext {
                        context: LogContext::default(),
                        last_used: base + Duration::from_millis(i),
                    },
                )
            })
            .collect();
        evict_stale_task_contexts(&mut contexts);
        assert!(contexts.len() < 10 && !contexts.is_empty());
        assert!(contexts.contains_key("9"));
        assert!(!contexts.contains_key("0"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn finished_task_contexts_do_not_accumulate() {
        for i in 0..(MAX_TASK_LOG_CONTEXTS * 3) {
            tokio::spawn(async move { set_session(&format!("s{i}")) })
                .await
                .unwrap();
        }
        let len = TASK_LOG_CONTEXTS.get().unwrap().lock().unwrap().len();
        assert!(len <= MAX_TASK_LOG_CONTEXTS, "{len}");
    }

    #[test]
    fn auth_log_redacts_secret_like_fields() {
        assert_eq!(redact_auth_field("api_key", "sk-secret"), "<redacted>");
        assert_eq!(
            redact_auth_field("callback_url", "https://example.com/?code=secret"),
            "<redacted>"
        );
    }

    #[test]
    fn auth_log_sanitizes_urls_and_control_characters() {
        assert_eq!(
            sanitize_log_value("failed\nhttps://login.example.com/cb?code=secret&state=abc"),
            "failed https://login.example.com/cb?<redacted>"
        );
    }

    #[test]
    fn structured_event_orders_and_redacts_fields() {
        let line = format_structured_event(
            "server_request",
            vec![
                ("z", "last"),
                ("api_key", "sk-secret"),
                ("a field", "hello world"),
            ],
        );
        assert_eq!(
            line,
            "EVENT event=server_request a_field=\"hello world\" api_key=<redacted> z=last"
        );
    }

    #[test]
    fn structured_event_redacts_url_queries() {
        let line = format_structured_event(
            "callback",
            vec![("url", "https://example.test/cb?code=secret&state=abc")],
        );
        assert_eq!(
            line,
            "EVENT event=callback url=https://example.test/cb?<redacted>"
        );
    }

    #[test]
    fn structured_event_keeps_non_secret_code_fields() {
        let line = format_structured_event("tool_done", vec![("exit_code", "127")]);
        assert_eq!(line, "EVENT event=tool_done exit_code=127");
    }

    #[test]
    fn diagnostic_field_names_are_not_redacted() {
        // The model-picker / login diagnostics intentionally avoid field names
        // that collide with the secret-redaction heuristic (which masks any
        // field whose name contains key/token/secret/credential/...). If any of
        // these regress, the uploaded logs we ask users for would show
        // `<redacted>` instead of the boolean/count/env-var-name we need.
        for name in [
            "env_var",
            "input_len",
            "optional",
            "anthropic_api",
            "openai_api",
            "azure_api",
            "copilot_cred",
            "session_provider",
            "routes_in",
            "by_provider",
            "requested_model",
            "route_provider",
        ] {
            assert_eq!(
                redact_auth_field(name, "value"),
                "value",
                "diagnostic field `{name}` should not be redacted",
            );
        }
    }

    fn test_log_dir(case: &str) -> PathBuf {
        use std::time::SystemTime;
        let dir = std::env::temp_dir().join(format!(
            "jcode-log-{case}-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir(&dir).expect("create temp log dir");
        dir
    }

    fn before_midnight() -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, 31)
            .unwrap()
            .and_hms_opt(23, 59, 59)
            .unwrap()
    }

    #[test]
    fn size_rollover_keeps_one_backup_and_redirects_stale_handles() {
        let dir = test_log_dir("size");
        let now = before_midnight();
        let active = dir.join("jcode-2026-12-31.log");
        let backup = dir.join("jcode-2026-12-31.1.log");
        let last_line = "[2026-12-31 23:59:59.000] [INFO] boundary\n";
        File::create(&active)
            .unwrap()
            .set_len(LOG_SEGMENT_BYTES - last_line.len() as u64)
            .unwrap();
        let mut first = Logger::open(dir.clone(), now.date()).unwrap();
        let mut second = Logger::open(dir.clone(), now.date()).unwrap();
        let mut dormant = Logger::open(dir.clone(), now.date()).unwrap();
        first.write_at(now, "INFO", "boundary");
        assert_eq!(active.metadata().unwrap().len(), LOG_SEGMENT_BYTES);
        assert!(!backup.exists());
        assert!(!dir.join(ROTATION_LOCK).exists());

        first.write_at(now, "INFO", "next");
        second.write_at(now, "INFO", "caught up");
        assert_eq!(backup.metadata().unwrap().len(), LOG_SEGMENT_BYTES);
        assert_eq!(
            fs::read_to_string(&active).unwrap(),
            "[2026-12-31 23:59:59.000] [INFO] next\n[2026-12-31 23:59:59.000] [INFO] caught up\n"
        );

        // An existing oversized file is renamed intact, not copied or truncated.
        let oversized = LOG_SEGMENT_BYTES * 2;
        OpenOptions::new()
            .write(true)
            .open(&active)
            .unwrap()
            .set_len(oversized)
            .unwrap();
        second.write_at(now, "INFO", "again");
        dormant.write_at(now, "INFO", "two generations behind");
        assert_eq!(backup.metadata().unwrap().len(), oversized);
        assert!(!dir.join("jcode-2026-12-31.2.log").exists());
        assert_eq!(
            fs::read_to_string(&active).unwrap(),
            "[2026-12-31 23:59:59.000] [INFO] again\n[2026-12-31 23:59:59.000] [INFO] two generations behind\n"
        );
        drop((first, second, dormant));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn racing_writers_rotate_the_same_full_file_once() {
        let dir = test_log_dir("racing");
        let now = before_midnight();
        let active = daily_path(&dir, now.date());
        File::create(&active)
            .unwrap()
            .set_len(LOG_SEGMENT_BYTES)
            .unwrap();
        let writers = (0..4)
            .map(|_| Logger::open(dir.clone(), now.date()).unwrap())
            .collect::<Vec<_>>();
        let start = std::sync::Barrier::new(writers.len());
        std::thread::scope(|scope| {
            for (id, mut writer) in writers.into_iter().enumerate() {
                let start = &start;
                scope.spawn(move || {
                    start.wait();
                    writer.write_at(now, "INFO", &format!("writer-{id}"));
                });
            }
        });
        let contents = fs::read_to_string(&active).unwrap();
        for id in 0..4 {
            assert_eq!(contents.matches(&format!("writer-{id}\n")).count(), 1);
        }
        assert_eq!(
            active.with_extension("1.log").metadata().unwrap().len(),
            LOG_SEGMENT_BYTES
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn busy_rotation_lock_times_out_and_next_write_recovers() {
        let dir = test_log_dir("busy");
        let now = before_midnight();
        let active = daily_path(&dir, now.date());
        File::create(&active)
            .unwrap()
            .set_len(LOG_SEGMENT_BYTES)
            .unwrap();
        let mut logger = Logger::open(dir.clone(), now.date()).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&active, dir.join(ROTATION_LOCK)).unwrap();
            assert!(rotation_lock(&dir).is_err());
            fs::remove_file(dir.join(ROTATION_LOCK)).unwrap();
        }

        let lock = rotation_lock(&dir).unwrap();
        // Release even if an accidental blocking lock would hang this test.
        let (release, done) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let result = done.recv_timeout(Duration::from_secs(1));
            drop(lock);
            result
        });
        logger.write_at(now, "INFO", "busy");
        let _ = release.send(());
        holder.join().unwrap().expect("logger blocked on rotation");
        assert_eq!(active.metadata().unwrap().len(), LOG_SEGMENT_BYTES);
        logger.write_at(now, "INFO", "recovered");
        assert_eq!(
            fs::read_to_string(active).unwrap(),
            "[2026-12-31 23:59:59.000] [INFO] recovered\n"
        );
        drop(logger);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_size_rollover_preserves_the_file_and_retries_during_daily_fallback() {
        let dir = test_log_dir("retry");
        let now = before_midnight();
        let midnight = now + chrono::Duration::seconds(1);
        let old = daily_path(&dir, now.date());
        let backup = old.with_extension("1.log");
        let new = daily_path(&dir, midnight.date());
        File::create(&old)
            .unwrap()
            .set_len(LOG_SEGMENT_BYTES)
            .unwrap();
        let mut logger = Logger::open(dir.clone(), now.date()).unwrap();
        fs::create_dir(&new).unwrap();
        fs::create_dir(&backup).unwrap();
        logger.write_at(midnight, "WARN", "blocked");
        assert_eq!(old.metadata().unwrap().len(), LOG_SEGMENT_BYTES);
        fs::remove_dir(&backup).unwrap();
        logger.write_at(midnight, "WARN", "recovered");
        assert_eq!(backup.metadata().unwrap().len(), LOG_SEGMENT_BYTES);
        assert_eq!(
            fs::read_to_string(old).unwrap(),
            "[2027-01-01 00:00:00.000] [WARN] recovered\n"
        );
        fs::remove_dir(&new).unwrap();
        logger.write_at(midnight, "INFO", "today");
        assert_eq!(
            fs::read_to_string(new).unwrap(),
            "[2027-01-01 00:00:00.000] [INFO] today\n"
        );
        drop(logger);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bounds_complete_records_at_utf8_boundaries() {
        let dir = test_log_dir("utf8");
        let now = before_midnight();
        let mut logger = Logger::open(dir.clone(), now.date()).unwrap();
        let prefix = "[2026-12-31 23:59:59.000] [INFO] ";
        let fit = MAX_RECORD_BYTES - prefix.len() - 1;
        let exact = "a".repeat(fit);
        logger.write_at(now, "INFO", &exact);
        let kept = "b".repeat(fit - TRUNCATED.len() - 1);
        let huge = format!("{kept}🦀{}", "c".repeat(4 * MAX_RECORD_BYTES));
        logger.write_at(now, "INFO", &huge);
        logger.write_at(now, "INFO", "after");
        assert_eq!(
            fs::read_to_string(daily_path(&dir, now.date())).unwrap(),
            format!("{prefix}{exact}\n{prefix}{kept}{TRUNCATED}\n{prefix}after\n")
        );
        let context = LogContext {
            session: Some(format!("{}🦀", "s".repeat(19))),
            provider: Some(huge),
            ..LogContext::default()
        };
        let prefix = context_prefix_for(&context);
        assert!(prefix.starts_with(&format!("[ses:{}|prv:", "s".repeat(19))));
        assert!(prefix.len() < MAX_RECORD_BYTES);
        drop(logger);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn daily_rollover_appends_and_retries_without_losing_a_line() {
        let dir = test_log_dir("rollover");
        let old = dir.join("jcode-2026-12-31.log");
        let new = dir.join("jcode-2027-01-01.log");
        let before = before_midnight();
        let midnight = before + chrono::Duration::seconds(1);
        let mut logger = Logger::open(dir.clone(), before.date()).unwrap();
        logger.write_at(before, "INFO", "before");
        // A failed open must not discard the message or give up for the day.
        fs::create_dir(&new).unwrap();
        logger.write_at(midnight, "WARN", "fallback");
        fs::remove_dir(&new).unwrap();
        fs::write(&new, "another generation\n").unwrap();
        logger.write_at(midnight, "INFO", "after");
        #[cfg(target_os = "linux")]
        {
            // The host compactor skips files with any open descriptor.
            let old_path = old.canonicalize().unwrap();
            assert!(
                !fs::read_dir("/proc/self/fd")
                    .unwrap()
                    .flatten()
                    .filter_map(|entry| fs::read_link(entry.path()).ok())
                    .any(|path| path == old_path)
            );
        }
        assert_eq!(
            fs::read_to_string(old).unwrap(),
            concat!(
                "[2026-12-31 23:59:59.000] [INFO] before\n",
                "[2027-01-01 00:00:00.000] [WARN] fallback\n",
            )
        );
        assert_eq!(
            fs::read_to_string(new).unwrap(),
            "another generation\n[2027-01-01 00:00:00.000] [INFO] after\n"
        );
        drop(logger);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cleanup_removes_only_old_jcode_logs() {
        use std::time::{Duration, SystemTime};
        let dir = test_log_dir("cleanup");

        let old_mtime = SystemTime::now() - Duration::from_secs(60 * 60 * 24 * 30); // 30 days

        let write = |name: &str, age_old: bool| {
            let path = dir.join(name);
            let mut f = File::create(&path).expect("create file");
            f.write_all(b"x").ok();
            if age_old {
                f.set_modified(old_mtime).expect("set mtime");
            }
            path
        };

        // Old log files that SHOULD be deleted.
        let old_log = write("jcode-2000-01-01.log", true);
        let old_backup = write("jcode-2000-01-01.1.log", true);
        let old_compacted = write("jcode-2000-01-01.zst.log", true);
        let old_desktop = write("jcode-desktop-2000-01-01.log", true);
        // Recent log file that SHOULD survive.
        let new_log = write("jcode-2099-01-01.log", false);
        let new_backup = write("jcode-2099-01-01.1.log", false);
        // Non-log data that SHOULD survive even though it is old.
        let old_memory = write("memory-events-2000-01-01.jsonl", true);
        let old_other = write("notes-2000-01-01.txt", true);
        // A subdirectory (e.g. `memory/`) must never be removed.
        let subdir = dir.join("memory");
        fs::create_dir_all(&subdir).expect("create subdir");

        cleanup_old_logs_in(&dir, Local::now());

        assert!(!old_log.exists(), "old jcode log should be deleted");
        assert!(!old_backup.exists(), "old backup should be deleted");
        assert!(
            !old_compacted.exists(),
            "old compacted log should be deleted"
        );
        assert!(!old_desktop.exists(), "old desktop log should be deleted");
        assert!(new_log.exists(), "recent jcode log must survive");
        assert!(new_backup.exists(), "recent backup must survive");
        assert!(old_memory.exists(), "memory-events jsonl must survive");
        assert!(old_other.exists(), "unrelated files must survive");
        assert!(subdir.is_dir(), "subdirectories must survive");

        fs::remove_dir_all(&dir).ok();
    }
}
