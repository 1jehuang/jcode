//! Fire-and-forget mobile push notifications through the Jcode API.
//!
//! Contract: `~/jcode-mobile/docs/PUSH.md`. The server POSTs
//! `{base}/push/send` with the account API key; the API Worker fans out to
//! APNs. Sends never block or fail a turn.

use crate::subscription_catalog::{
    DEFAULT_JCODE_API_BASE, JCODE_API_BASE_ENV, JCODE_API_KEY_ENV, JCODE_ENV_FILE,
};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Finished turns shorter than this do not push (user is likely watching).
pub const MIN_TURN_DURATION_FOR_PUSH: Duration = Duration::from_secs(20);
/// Back-off after the API reports no registered devices.
pub const NO_DEVICES_SUPPRESS: Duration = Duration::from_secs(10 * 60);
const SEND_TIMEOUT: Duration = Duration::from_secs(5);
// Allow the TUI's three-second automatic failover countdown to restart work.
const ERROR_PUSH_GRACE: Duration = Duration::from_secs(10);
static PENDING_ERRORS: Mutex<Option<HashMap<String, Arc<AtomicBool>>>> = Mutex::new(None);

fn queue_pending_error(session_id: &str) -> Arc<AtomicBool> {
    let token = Arc::new(AtomicBool::new(false));
    if let Ok(mut pending) = PENDING_ERRORS.lock()
        && let Some(previous) = pending
            .get_or_insert_with(HashMap::new)
            .insert(session_id.to_owned(), token.clone())
    {
        previous.store(true, Ordering::Release);
    }
    token
}

fn finish_pending_error(session_id: &str, token: &Arc<AtomicBool>) -> bool {
    if let Ok(mut pending) = PENDING_ERRORS.lock()
        && let Some(map) = pending.as_mut()
        && map
            .get(session_id)
            .is_some_and(|current| Arc::ptr_eq(current, token))
    {
        map.remove(session_id);
    }
    !token.load(Ordering::Acquire)
}

fn cancel_pending_error(session_id: &str) {
    if let Ok(mut pending) = PENDING_ERRORS.lock()
        && let Some(token) = pending.as_mut().and_then(|map| map.remove(session_id))
    {
        token.store(true, Ordering::Release);
    }
}

/// Timing labels are deliberately static, never payloads, URLs or errors.
struct PushTiming {
    stage: &'static str,
    outcome: &'static str,
    start: Instant,
}

impl PushTiming {
    fn new(stage: &'static str) -> Self {
        Self {
            stage,
            outcome: "cancelled",
            start: Instant::now(),
        }
    }

    fn finish(mut self, outcome: &'static str) {
        self.outcome = outcome;
    }
}

impl Drop for PushTiming {
    fn drop(&mut self) {
        crate::logging::info(&format!(
            "[CLOUD_TIMING] operation=mobile_push stage={} outcome={} duration_ms={}",
            self.stage,
            self.outcome,
            self.start.elapsed().as_millis()
        ));
    }
}
const BODY_MAX_CHARS: usize = 180;
pub const OPT_OUT_ENV: &str = "JCODE_MOBILE_PUSH";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PushKind {
    TurnDone,
    TurnError,
    NeedsInput,
    Wake,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushPayload {
    pub kind: PushKind,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_title: Option<String>,
    /// The session's own name. The API shows it on the notification's second
    /// line, leaving `session_title` as a short where/what/how-long headline.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_name: Option<String>,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<u64>,
    /// Where the session runs: `Cloud` or this machine's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// Repository (or directory) the session works in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// How long the turn that triggered this push ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u64>,
}

/// Context shown ahead of the session name so a notification says where it
/// came from before anything else.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushLabels {
    pub origin: Option<String>,
    pub repo: Option<String>,
    pub elapsed: Option<Duration>,
    pub todos: Option<crate::agents_status::TodoProgress>,
}

impl PushLabels {
    /// Labels for a live session. `working_dir` falls back to the saved
    /// session's directory when the caller does not have it at hand.
    pub fn for_session(
        session_id: &str,
        working_dir: Option<&str>,
        elapsed: Option<Duration>,
    ) -> Self {
        if cfg!(test) {
            return Self::default();
        }
        let saved;
        let dir = match working_dir {
            Some(dir) => Some(dir),
            None => {
                saved = lookup_session_working_dir(session_id);
                saved.as_deref()
            }
        };
        Self {
            origin: Some(origin_label().to_string()),
            repo: dir.and_then(|dir| repo_label(std::path::Path::new(dir))),
            elapsed,
            todos: crate::todo::load_todos(session_id)
                .ok()
                .and_then(|items| crate::agents_status::TodoProgress::from_items(&items)),
        }
    }
}

const CLOUD_ORIGIN: &str = "Cloud";
const LABEL_SEPARATOR: &str = " \u{00B7} ";
const LABEL_MAX_CHARS: usize = 24;
const TITLE_MAX_CHARS: usize = 120;

/// `Cloud` on a managed Jcode Cloud machine, otherwise this machine's name.
pub(crate) fn origin_label() -> &'static str {
    static LABEL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    LABEL.get_or_init(|| {
        if crate::mobile_runner::is_cloud_machine() {
            return CLOUD_ORIGIN.to_string();
        }
        let read = |path: &str| match std::fs::read_to_string(path) {
            Ok(value) => Some(value),
            Err(error) => {
                crate::logging::info(&format!("Machine label source {path} unavailable: {error}"));
                None
            }
        };
        machine_label(
            read("/sys/devices/virtual/dmi/id/product_name").as_deref(),
            match jcode_env::var("HOSTNAME") {
                Ok(hostname) => Some(hostname),
                Err(std::env::VarError::NotPresent) => None,
                Err(error) => {
                    crate::logging::warn(&format!("Invalid HOSTNAME for machine label: {error}"));
                    None
                }
            }
            .or_else(|| read("/etc/hostname"))
            .as_deref(),
        )
    })
}

/// Short human name for a machine: the hardware model without its SKU code
/// (`XPS 14 DA14260` reads as `XPS 14`), else the hostname, else `Local`.
fn machine_label(product_name: Option<&str>, host_name: Option<&str>) -> String {
    // SKU codes mix letters and digits in one long token; model words do not.
    let is_sku = |token: &str| {
        token.chars().count() >= 5
            && token.chars().any(|c| c.is_ascii_digit())
            && token.chars().any(|c| c.is_alphabetic())
    };
    let placeholder = |name: &str| {
        let lower = name.to_ascii_lowercase();
        [
            "system product name",
            "to be filled",
            "default string",
            "virtual machine",
            "standard pc",
            "not specified",
        ]
        .iter()
        .any(|p| lower.contains(p))
    };
    let model = product_name
        .map(|name| {
            name.split_whitespace()
                .filter(|token| !is_sku(token))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|name| !name.is_empty() && !placeholder(name));
    let host = host_name
        .map(|host| host.trim().split('.').next().unwrap_or("").to_string())
        .filter(|host| !host.is_empty() && host != "localhost");
    truncate_chars(
        &model.or(host).unwrap_or_else(|| "Local".to_string()),
        LABEL_MAX_CHARS,
    )
}

/// Name of the repository containing `dir`, else the directory's own name.
/// The home directory and filesystem root identify nothing, so they are
/// left unlabeled.
fn repo_label(dir: &std::path::Path) -> Option<String> {
    let home = jcode_env::home_dir();
    let root = dir
        .ancestors()
        .take_while(|p| Some(*p) != home.as_deref())
        .find(|p| p.join(".git").exists())
        .unwrap_or(dir);
    if Some(root) == home.as_deref() {
        return None;
    }
    let name = root.file_name()?.to_string_lossy();
    let name = name.trim();
    (!name.is_empty()).then(|| truncate_chars(name, LABEL_MAX_CHARS))
}

fn lookup_session_working_dir(session_id: &str) -> Option<String> {
    if session_id.is_empty() {
        return None;
    }
    match crate::session::Session::load_startup_stub(session_id) {
        Ok(session) => session.working_dir,
        Err(error) => {
            crate::logging::info(&format!(
                "Push session directory unavailable for {session_id}: {error}"
            ));
            None
        }
    }
}

fn humanize_duration(elapsed: Duration) -> String {
    humanize_secs(&elapsed.as_secs().to_string())
}

pub fn build_payload(
    kind: PushKind,
    session_id: &str,
    session_title: Option<&str>,
    body: &str,
    turn_id: Option<u64>,
) -> PushPayload {
    build_payload_with(
        kind,
        session_id,
        session_title,
        body,
        turn_id,
        &PushLabels::for_session(session_id, None, None),
    )
}

pub fn build_payload_with(
    kind: PushKind,
    session_id: &str,
    session_title: Option<&str>,
    body: &str,
    turn_id: Option<u64>,
    labels: &PushLabels,
) -> PushPayload {
    let requested = kind;
    let title = session_title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| truncate_chars(&plain_inline(t), 120))
        .or_else(|| lookup_session_title(session_id));
    // An answer that ends by asking the user something is waiting on them.
    let (kind, summary) = match kind {
        PushKind::TurnDone => match trailing_question(body) {
            Some(question) => (PushKind::NeedsInput, question),
            None => (kind, summarize_answer(body)),
        },
        PushKind::NeedsInput => (
            kind,
            trailing_question(body).unwrap_or_else(|| summarize_answer(body)),
        ),
        PushKind::TurnError => (kind, summarize_error(body)),
        PushKind::Wake => (kind, summarize_wake(body)),
    };
    let collapsed = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    let body = if collapsed.is_empty() {
        match kind {
            PushKind::TurnDone => "Turn finished".to_string(),
            PushKind::TurnError => "Turn failed".to_string(),
            PushKind::NeedsInput => "Waiting for your input".to_string(),
            PushKind::Wake => "Session update".to_string(),
        }
    } else {
        truncate_words(&collapsed, BODY_MAX_CHARS)
    };
    let duration_secs = labels.elapsed.map(|elapsed| elapsed.as_secs());
    // Each line has one job. The headline says where the session runs, which
    // repo, what happened and how long it took, and is short enough to fit a
    // lock screen. The session name gets the second line to itself and the
    // body carries only the result.
    let clean_label = |label: &Option<String>| {
        label
            .as_deref()
            .map(|l| {
                let normalized = plain_inline(l)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                truncate_chars(&normalized, LABEL_MAX_CHARS)
            })
            .filter(|l| !l.is_empty())
    };
    let origin = clean_label(&labels.origin);
    let repo = clean_label(&labels.repo);
    let run_time = labels.elapsed.map(humanize_duration);
    let mut status = match (kind_status(kind), run_time) {
        // A finished turn needs no word beyond its check mark and run time.
        (_, Some(time)) if kind == PushKind::TurnDone => format!("{} {time}", kind_marker(kind)),
        (word, Some(time)) => format!("{} {word}{LABEL_SEPARATOR}{time}", kind_marker(kind)),
        (word, None) => format!("{} {word}", kind_marker(kind)),
    };
    if requested == PushKind::TurnDone
        && let Some(progress) = labels.todos.and_then(todo_indicator)
    {
        status = format!("{progress}{LABEL_SEPARATOR}{status}");
    }
    // Reserve the complete progress/status/runtime suffix before budgeting labels.
    let context_budget = TITLE_MAX_CHARS
        .saturating_sub(status.chars().count() + 2 * LABEL_SEPARATOR.chars().count());
    let context_cap = LABEL_MAX_CHARS.min(context_budget / 2);
    let origin = origin.map(|label| truncate_chars(&label, context_cap));
    let repo = repo.map(|label| truncate_chars(&label, context_cap));
    let headline = [origin.clone(), repo.clone(), Some(status)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(LABEL_SEPARATOR);
    let session_name = title;
    let title = Some(truncate_chars(&headline, TITLE_MAX_CHARS));
    PushPayload {
        kind,
        session_id: session_id.to_string(),
        session_title: title,
        session_name,
        body,
        // Message ids are random u64s. JSON numbers above 2^53 lose precision
        // in JavaScript and the API rejects them, so fold into the safe range.
        turn_id: turn_id.map(|id| id & JS_SAFE_INT_MASK),
        origin,
        repo,
        duration_secs,
    }
}

/// Keep large plans bounded while retaining their actual task count.
fn todo_indicator(progress: crate::agents_status::TodoProgress) -> Option<String> {
    let total = progress.total;
    if total == 0 {
        return None;
    }
    let done = progress.done.min(total);
    let active = progress.active.min(total - done);
    let bubbles = if total <= 8 {
        format!(
            "{}{}{}",
            "●".repeat(done as usize),
            "◐".repeat(active as usize),
            "○".repeat((total - done - active) as usize)
        )
    } else {
        // Same filled/empty glyph convention as the info widget's limit bar.
        let filled = (u64::from(done) * 8 / u64::from(total)) as usize;
        format!("{}{}", "▰".repeat(filled), "▱".repeat(8 - filled))
    };
    Some(format!("{bubbles} {done}/{total}"))
}

const JS_SAFE_INT_MASK: u64 = (1 << 53) - 1;

pub fn kind_marker(kind: PushKind) -> &'static str {
    match kind {
        PushKind::TurnDone => "\u{2705}",   // white check mark
        PushKind::TurnError => "\u{274C}",  // cross mark
        PushKind::NeedsInput => "\u{2753}", // question mark
        PushKind::Wake => "\u{23F0}",       // alarm clock
    }
}

/// The word that follows the marker in the headline.
fn kind_status(kind: PushKind) -> &'static str {
    match kind {
        PushKind::TurnDone => "Done",
        PushKind::TurnError => "Failed",
        PushKind::NeedsInput => "Needs input",
        PushKind::Wake => "Update",
    }
}

fn lookup_session_title(session_id: &str) -> Option<String> {
    if cfg!(test) || session_id.is_empty() {
        return None;
    }
    crate::process_title::terminal_display_title_for_id(session_id)
        .map(|t| plain_inline(t.trim()))
        .filter(|t| !t.is_empty())
        .map(|t| truncate_chars(&t, 120))
}

#[path = "mobile_push_summary.rs"]
mod mobile_push_summary;
use mobile_push_summary::*;

/// Tracks the "no devices" back-off window.
#[derive(Debug, Default)]
pub struct Suppression {
    until: Option<Instant>,
}

impl Suppression {
    pub fn is_suppressed(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }

    pub fn record_reply(&mut self, devices: Option<u64>, now: Instant) {
        self.until = match devices {
            Some(0) => Some(now + NO_DEVICES_SUPPRESS),
            _ => None,
        };
    }
}

/// How long an identical error for the same session stays quiet.
const REPEAT_ERROR_QUIET: Duration = Duration::from_secs(10 * 60);

/// Remembers the last error pushed per session so a retry loop that keeps
/// failing the same way notifies once, not on every attempt.
#[derive(Debug, Default)]
pub struct RepeatGuard {
    last: std::collections::HashMap<String, (String, Instant)>,
}

impl RepeatGuard {
    /// True when this exact error was already pushed for the session inside
    /// the quiet window. Otherwise records it and returns false.
    pub fn is_repeat(&mut self, session_id: &str, body: &str, now: Instant) -> bool {
        self.last
            .retain(|_, (_, at)| now.saturating_duration_since(*at) < REPEAT_ERROR_QUIET);
        match self.last.get(session_id) {
            Some((last, _)) if last == body => true,
            _ => {
                self.last
                    .insert(session_id.to_string(), (body.to_string(), now));
                false
            }
        }
    }

    /// Any other notification for the session ends the quiet window.
    pub fn clear(&mut self, session_id: &str) {
        self.last.remove(session_id);
    }
}

static REPEAT_ERRORS: std::sync::LazyLock<Mutex<RepeatGuard>> =
    std::sync::LazyLock::new(|| Mutex::new(RepeatGuard::default()));

static SUPPRESSION: Mutex<Suppression> = Mutex::new(Suppression { until: None });

/// True while the API recently reported no registered devices.
pub(crate) fn devices_suppressed() -> bool {
    SUPPRESSION
        .lock()
        .map(|s| s.is_suppressed(Instant::now()))
        .unwrap_or(false)
}

fn env_opted_out(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "off" | "no")
    )
}

pub(crate) fn enabled() -> bool {
    let opt_out = match jcode_env::var(OPT_OUT_ENV) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => {
            crate::logging::warn(&format!("invalid mobile push opt-out setting: {error}"));
            return false;
        }
    };
    if env_opted_out(opt_out.as_deref()) {
        return false;
    }
    crate::config::config().server.mobile_push != Some(false)
}

pub(crate) fn credentials() -> Option<(String, String)> {
    let key = crate::provider_catalog::load_api_key_from_env_or_config(
        JCODE_API_KEY_ENV,
        JCODE_ENV_FILE,
    )?;
    let base = crate::provider_catalog::load_env_value_from_env_or_config(
        JCODE_API_BASE_ENV,
        JCODE_ENV_FILE,
    )
    .filter(|b| !b.trim().is_empty())
    .unwrap_or_else(|| DEFAULT_JCODE_API_BASE.to_string());
    Some((key, base.trim().trim_end_matches('/').to_string()))
}

/// Threshold for sessions a `jcode-ios` client attached to: push every turn.
pub const MIN_TURN_DURATION_FOR_IOS_SESSION: Duration = Duration::ZERO;
pub const IOS_CLIENT_PREFIX: &str = "jcode-ios";

static IOS_SESSIONS: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static CANCELLED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn set_insert(set: &Mutex<Option<HashSet<String>>>, id: &str) {
    if let Ok(mut g) = set.lock() {
        g.get_or_insert_with(HashSet::new).insert(id.to_string());
    }
}

fn set_remove(set: &Mutex<Option<HashSet<String>>>, id: &str) -> bool {
    let mut guard = set.lock().unwrap_or_else(|error| {
        crate::logging::warn("recovering poisoned mobile push session state");
        error.into_inner()
    });
    guard.as_mut().is_some_and(|sessions| sessions.remove(id))
}

/// Record that a client named `client_name` attached to `session_id`.
pub fn note_client_attached(session_id: &str, client_name: &str) {
    if client_name.starts_with(IOS_CLIENT_PREFIX) {
        set_insert(&IOS_SESSIONS, session_id);
    }
}

fn is_ios_session(session_id: &str) -> bool {
    let guard = IOS_SESSIONS.lock().unwrap_or_else(|error| {
        crate::logging::warn("recovering poisoned mobile push iOS session state");
        error.into_inner()
    });
    guard
        .as_ref()
        .is_some_and(|sessions| sessions.contains(session_id))
}

/// A user cancel was requested; the ending turn must not push.
pub fn mark_cancelled(session_id: &str) {
    cancel_pending_error(session_id);
    set_insert(&CANCELLED, session_id);
}

pub fn clear_cancelled(session_id: &str) {
    cancel_pending_error(session_id);
    set_remove(&CANCELLED, session_id);
}

/// Consume the cancel marker for a finished turn.
pub fn take_cancelled(session_id: &str) -> bool {
    set_remove(&CANCELLED, session_id)
}

fn threshold_for(ios_session: bool) -> Duration {
    if ios_session {
        MIN_TURN_DURATION_FOR_IOS_SESSION
    } else {
        MIN_TURN_DURATION_FOR_PUSH
    }
}

/// Whether a finished turn of this session and duration should push.
pub fn should_push_turn_done(session_id: &str, elapsed: Duration) -> bool {
    elapsed >= threshold_for(is_ios_session(session_id))
}

/// Queue a push. Returns immediately; never errors.
pub fn notify(
    kind: PushKind,
    session_id: &str,
    session_title: Option<&str>,
    body: &str,
    turn_id: Option<u64>,
) {
    notify_turn(kind, session_id, session_title, body, turn_id, None, None);
}

/// Queue a push for a turn that just ended, labeled with how long it ran and
/// the directory it worked in.
pub fn notify_turn(
    kind: PushKind,
    session_id: &str,
    session_title: Option<&str>,
    body: &str,
    turn_id: Option<u64>,
    working_dir: Option<&str>,
    elapsed: Option<Duration>,
) {
    if cfg!(test) {
        return;
    }
    let requested = kind;
    if !enabled() {
        record(
            requested,
            None,
            body,
            "skipped",
            Some("disabled by config or JCODE_MOBILE_PUSH"),
            None,
        );
        return;
    }
    if SUPPRESSION
        .lock()
        .map(|s| s.is_suppressed(Instant::now()))
        .unwrap_or(false)
    {
        crate::logging::debug("mobile push suppressed: no registered devices");
        record(
            requested,
            None,
            body,
            "skipped",
            Some("no registered devices (10 min back-off)"),
            None,
        );
        return;
    }
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        record(
            requested,
            None,
            body,
            "skipped",
            Some("no tokio runtime"),
            None,
        );
        return;
    };
    let payload = build_payload_with(
        kind,
        session_id,
        session_title,
        body,
        turn_id,
        &PushLabels::for_session(session_id, working_dir, elapsed),
    );
    let source = body.to_string();
    let pending_error = if payload.kind == PushKind::TurnError {
        Some(queue_pending_error(session_id))
    } else {
        cancel_pending_error(session_id);
        None
    };
    handle.spawn(async move {
        if let Some(token) = pending_error {
            tokio::time::sleep(ERROR_PUSH_GRACE).await;
            if !finish_pending_error(&payload.session_id, &token) {
                record(
                    requested,
                    Some(&payload),
                    &source,
                    "skipped",
                    Some("session resumed or cancelled during error grace period"),
                    None,
                );
                return;
            }
        }
        if let Ok(mut guard) = REPEAT_ERRORS.lock() {
            if payload.kind != PushKind::TurnError {
                guard.clear(&payload.session_id);
            } else if guard.is_repeat(&payload.session_id, &payload.body, Instant::now()) {
                record(
                    requested,
                    Some(&payload),
                    &source,
                    "skipped",
                    Some("same error already pushed for this session (10 min quiet window)"),
                    None,
                );
                return;
            }
        }
        let Some((key, base)) = credentials() else {
            record(
                requested,
                Some(&payload),
                &source,
                "skipped",
                Some("not signed in (no JCODE_API_KEY)"),
                None,
            );
            return;
        };
        let mut attempt = send(&key, &base, &payload).await;
        // Transient network failures (DNS, reset, timeout) get one retry.
        if attempt.0 == "error" && attempt.2.is_none() {
            tokio::time::sleep(Duration::from_secs(3)).await;
            attempt = send(&key, &base, &payload).await;
            if let Some(detail) = attempt.1.as_mut() {
                detail.push_str(" (after retry)");
            }
        }
        let (outcome, detail, status) = attempt;
        record(
            requested,
            Some(&payload),
            &source,
            outcome,
            detail.as_deref(),
            status,
        );
    });
}

/// Record a turn that deliberately did not push, so the history explains
/// missing notifications too.
pub fn note_skipped(kind: PushKind, reason: &str) {
    if !cfg!(test) {
        record(kind, None, "", "skipped", Some(reason), None);
    }
}

/// Append one line per push attempt to `~/.jcode/logs/mobile-push.jsonl`:
/// what was requested, the exact payload sent, a source excerpt, and the
/// outcome. This is the push history used to debug notification quality.
fn record(
    requested: PushKind,
    payload: Option<&PushPayload>,
    source: &str,
    outcome: &str,
    detail: Option<&str>,
    http_status: Option<u16>,
) {
    use std::io::Write;
    let line = serde_json::json!({
        "ts": chrono::Utc::now().to_rfc3339(),
        "requested_kind": requested,
        "outcome": outcome,
        "detail": detail,
        "http_status": http_status,
        "payload": payload,
        "source_chars": source.chars().count(),
        "source_excerpt": truncate_chars(source, 1500),
    });
    crate::logging::info(&format!(
        "mobile push {:?} {outcome}{}",
        payload.map(|p| p.kind).unwrap_or(requested),
        // No detail is a normal outcome, not a failed operation.
        match detail {
            Some(detail) => format!(": {detail}"),
            None => String::new(),
        }
    ));
    let Some(dir) = jcode_env::home_dir().map(|h| h.join(".jcode").join("logs")) else {
        return;
    };
    if let Err(error) = std::fs::create_dir_all(&dir) {
        crate::logging::warn(&format!(
            "cannot create mobile push history directory: {error}"
        ));
        return;
    }
    let path = dir.join("mobile-push.jsonl");
    // Keep the history bounded: rotate once past 5 MB.
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 5 * 1024 * 1024)
        && let Err(error) = std::fs::rename(&path, dir.join("mobile-push.1.jsonl"))
    {
        crate::logging::warn(&format!("cannot rotate mobile push history: {error}"));
        return;
    }
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        Ok(mut file) => {
            if let Err(error) = writeln!(file, "{line}") {
                crate::logging::warn(&format!("cannot write mobile push history: {error}"));
            }
        }
        Err(error) => crate::logging::warn(&format!("cannot open mobile push history: {error}")),
    }
}

#[derive(serde::Deserialize)]
struct SendReply {
    #[serde(default)]
    sent: Option<u64>,
    #[serde(default)]
    devices: Option<u64>,
}

/// Explicit user-requested handoff. Unlike automatic turn notifications this
/// bypasses duration thresholds, opt-outs, and the no-devices suppression cache.
pub async fn request_mobile_resume(
    session_id: &str,
    title: Option<&str>,
) -> anyhow::Result<String> {
    let (key, base) = credentials().ok_or_else(|| {
        anyhow::anyhow!(
            "Sign in first with `jcode account login` (or `/login jcode`), then retry /mobile."
        )
    })?;
    let payload = build_payload(
        PushKind::Wake,
        session_id,
        title,
        "Tap to resume this session on Jcode Cloud.",
        None,
    );
    send_mobile_resume(&key, &base, &payload).await
}

async fn send_mobile_resume(
    key: &str,
    base: &str,
    payload: &PushPayload,
) -> anyhow::Result<String> {
    let total = PushTiming::new("total");
    let result = send_mobile_resume_inner(key, base, payload).await;
    total.finish(if result.is_ok() { "delivered" } else { "error" });
    result
}

async fn send_mobile_resume_inner(
    key: &str,
    base: &str,
    payload: &PushPayload,
) -> anyhow::Result<String> {
    let http = PushTiming::new("http_send");
    let result = crate::provider::shared_http_client()
        .post(format!("{base}/push/send"))
        .bearer_auth(key)
        .json(&payload)
        .timeout(SEND_TIMEOUT)
        .send()
        .await;
    http.finish(if result.is_ok() { "response" } else { "error" });
    let response = result?.error_for_status()?;
    let body = PushTiming::new("body");
    let result = response.json::<SendReply>().await;
    body.finish(if result.is_ok() { "decoded" } else { "error" });
    let reply = result?;
    match (reply.devices, reply.sent) {
        (Some(0), _) => anyhow::bail!(
            "No mobile devices registered. Open the Jcode app, sign in to the same account, and enable notifications, then retry /mobile."
        ),
        (_, Some(sent)) if sent > 0 => Ok(format!(
            "Mobile notification sent to {sent} device(s). Tap it to open this session."
        )),
        _ => anyhow::bail!(
            "No mobile notification was delivered. Check notification permissions in the Jcode app, then retry /mobile."
        ),
    }
}

async fn send(
    key: &str,
    base: &str,
    payload: &PushPayload,
) -> (&'static str, Option<String>, Option<u16>) {
    let total = PushTiming::new("total");
    let result = send_inner(key, base, payload).await;
    total.finish(result.0);
    result
}

async fn send_inner(
    key: &str,
    base: &str,
    payload: &PushPayload,
) -> (&'static str, Option<String>, Option<u16>) {
    let http = PushTiming::new("http_send");
    let result = crate::provider::shared_http_client()
        .post(format!("{base}/push/send"))
        .bearer_auth(key)
        .json(payload)
        .timeout(SEND_TIMEOUT)
        .send()
        .await;
    http.finish(if result.is_ok() { "response" } else { "error" });
    match result {
        Ok(resp) if resp.status().is_success() => {
            let status = resp.status().as_u16();
            let body = PushTiming::new("body");
            let result = resp.json::<SendReply>().await;
            body.finish(if result.is_ok() { "decoded" } else { "error" });
            let reply = match result {
                Ok(reply) => reply,
                Err(error) => {
                    return (
                        "error",
                        Some(format!("invalid reply: {error}")),
                        Some(status),
                    );
                }
            };
            let devices = reply.devices;
            if let Ok(mut s) = SUPPRESSION.lock() {
                s.record_reply(devices, Instant::now());
            }
            let detail = format!("sent={:?} devices={:?}", reply.sent, devices);
            let outcome = match (reply.sent, devices) {
                (_, Some(0)) => "no_devices",
                (Some(n), _) if n > 0 => "delivered",
                _ => "undelivered",
            };
            (outcome, Some(detail), Some(status))
        }
        Ok(resp) => {
            let status = resp.status().as_u16();
            // Keep the API's error body: it says exactly which field was rejected.
            let timing = PushTiming::new("body");
            let result = resp.text().await;
            timing.finish(if result.is_ok() { "read" } else { "error" });
            let body = match result {
                Ok(body) => body,
                Err(error) => format!("unable to read rejection body: {error}"),
            };
            crate::logging::warn(&format!(
                "mobile push {:?} rejected: HTTP {status}: {}",
                payload.kind,
                truncate_chars(&body, 300)
            ));
            ("rejected", Some(truncate_chars(&body, 500)), Some(status))
        }
        Err(error) => {
            let detail = crate::util::format_error_chain(&anyhow::Error::from(error));
            crate::logging::warn(&format!("mobile push failed: {detail}"));
            ("error", Some(detail), None)
        }
    }
}

#[cfg(test)]
#[path = "mobile_push_http_tests.rs"]
mod http_tests;

#[cfg(test)]
#[path = "mobile_push_tests.rs"]
mod tests;
