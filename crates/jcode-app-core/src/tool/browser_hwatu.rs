//! Hwatu browser provider: drives the hwatu daemon (headless WebKit)
//! over its newline-delimited JSON Unix socket. No focus is ever
//! stolen: hwatu windows are headless by construction. Promotion to a
//! visible window only happens through the Linux relay's queued handoff
//! when a human factor is genuinely required; the native macOS daemon
//! has no focus verb at all and answers auth pages as data.
//!
//! Selection: `browser: "hwatu"` forces this provider; `auto` prefers
//! it whenever a daemon socket answers a ping (or `hwatu`/`hwatud` is
//! on PATH to spawn one). The Firefox extension bridge remains the
//! fallback for `auto` and the explicit `firefox` choice.
//!
//! Protocol: each request is one JSON line tagged `cmd` (hwatu-ipc's
//! serde representation); each response is one JSON line tagged
//! `status`. The daemon is warm and local, so a fresh connection per
//! command costs microseconds and avoids connection-state management.

use super::{ToolContext, ToolOutput};
use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::Mutex;

/// Where the hwatu daemon listens. Mirrors hwatu-ipc's resolution:
/// `HWATU_SOCKET` overrides, then `$XDG_RUNTIME_DIR/hwatu.sock`, then
/// the uid-scoped tmp path. On macOS a native daemon socket
/// (`HWATU_NATIVE_SOCKET` or `~/.hwatu/hwatu.sock`) is preferred when it
/// answers; the Docker-relay socket stays the fallback.
pub fn socket_path() -> PathBuf {
    endpoint().path
}

/// One candidate daemon endpoint: where to connect plus how to label it.
struct Endpoint {
    path: PathBuf,
    transport: &'static str,
}

/// Ordered candidate endpoints. Explicit config wins; on macOS the native
/// socket is probed before the Docker-relay default. Never empty.
fn endpoints() -> Vec<Endpoint> {
    let mut out = Vec::new();
    if let Ok(path) = std::env::var("HWATU_SOCKET") {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            out.push(Endpoint {
                path: PathBuf::from(trimmed),
                transport: "explicit",
            });
            return out;
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(path) = std::env::var("HWATU_NATIVE_SOCKET") {
            if !path.trim().is_empty() {
                out.push(Endpoint {
                    path: PathBuf::from(path.trim()),
                    transport: "native",
                });
            }
        }
        if let Some(home) = std::env::var("HOME").ok() {
            out.push(Endpoint {
                path: PathBuf::from(home).join(".hwatu").join("hwatu.sock"),
                transport: "native",
            });
        }
        if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
            out.push(Endpoint {
                path: PathBuf::from(dir).join("hwatu.sock"),
                transport: "relay",
            });
        }
        let uid = unsafe { libc::geteuid() };
        out.push(Endpoint {
            path: PathBuf::from(format!("/tmp/hwatu-{uid}.sock")),
            transport: "relay",
        });
        return out;
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
            out.push(Endpoint {
                path: PathBuf::from(dir).join("hwatu.sock"),
                transport: "direct",
            });
        }
        let uid = unsafe { libc::geteuid() };
        out.push(Endpoint {
            path: PathBuf::from(format!("/tmp/hwatu-{uid}.sock")),
            transport: "direct",
        });
        out
    }
}

/// Pick the first endpoint whose socket file exists, else the default.
/// Headless invariant: the transport never changes window visibility;
/// every open is forced to headless in `hwatu_request` regardless of
/// which endpoint answers.
fn endpoint() -> Endpoint {
    let mut candidates = endpoints();
    let fallback = candidates.pop().expect("endpoints never empty");
    for candidate in &candidates {
        if candidate.path.exists() {
            return Endpoint {
                path: candidate.path.clone(),
                transport: candidate.transport,
            };
        }
    }
    fallback
}

/// Device class for status reporting: mac model when detectable.
fn device() -> String {
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = std::process::Command::new("sysctl")
            .arg("-n")
            .arg("hw.model")
            .output()
        {
            let model = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !model.is_empty() {
                return model;
            }
        }
        return "mac".to_string();
    }
    #[cfg(target_os = "linux")]
    {
        return "linux".to_string();
    }
    #[cfg(target_os = "windows")]
    {
        return "windows".to_string();
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        return std::env::consts::OS.to_string();
    }
}

/// Headless is the invariant: agent windows must never steal focus.
/// Reject raw verbs that materialize windows; humans opt in through
/// hwatu's own `focus` CLI, never through the agent tool.
fn reject_focus_stealing(cmd: &str) -> Result<()> {
    match cmd {
        "focus" | "jump" => bail!(
            "hwatu: {cmd} would steal focus; agent windows stay headless. Use `hwatu focus` from a human shell for hand-off."
        ),
        "handoff" => {
            // Queued hand-offs are focus-safe; immediate ones are not.
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Force an open-style request headless regardless of caller params.
fn force_headless(req: &mut Map<String, Value>) {
    req.insert("mode".into(), json!("headless"));
}

/// Walk nested daemon verbs inside batch/try_until params and enforce the
/// headless invariant: nested opens are forced headless, focus grabs and
/// immediate hand-offs are rejected. Unknown nested shapes pass through
/// for the daemon to validate.
fn sanitize_nested(req: &mut Map<String, Value>, key: &str) -> Result<()> {
    let Some(actions) = req.get_mut(key).and_then(Value::as_array_mut) else {
        return Ok(());
    };
    for action in actions.iter_mut() {
        let Some(obj) = action.as_object_mut() else {
            continue;
        };
        let cmd = obj
            .get("cmd")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if cmd.is_empty() {
            continue;
        }
        reject_focus_stealing(&cmd)?;
        if cmd == "open" {
            obj.insert("mode".into(), json!("headless"));
        }
        if cmd == "handoff" && obj.get("now").and_then(Value::as_bool) == Some(true) {
            bail!("hwatu: nested handoff with now=true would steal focus; queue it instead.");
        }
    }
    Ok(())
}

/// The endpoint that answered most recently. Window ids are only valid
/// on the daemon that issued them, so once a session is live every
/// request stays on that daemon instead of re-resolving per call.
static LIVE_ENDPOINT: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

fn live_store() -> &'static Mutex<Option<PathBuf>> {
    LIVE_ENDPOINT.get_or_init(|| Mutex::new(None))
}

async fn sticky_endpoint() -> Option<PathBuf> {
    live_store().lock().await.clone()
}

async fn remember_live(path: PathBuf) {
    *live_store().lock().await = Some(path);
}

/// True when this error is the native M1 daemon declining an
/// unimplemented verb, as opposed to a dead socket or a real
/// page-level failure.
pub(crate) fn is_native_gap_err(err: &anyhow::Error) -> bool {
    let msg = err.to_string();
    msg.contains("unsupported on mac native M1") || msg.contains("unsupported on mac native M2")
}

/// One request/response roundtrip on a fresh connection.
/// Uses the sticky live endpoint when one is set (window ids are only
/// valid on the daemon that issued them); otherwise the preferred
/// endpoint, then gap fallback: verbs the native M1 daemon does not
/// implement yet (click/type/press/input) retry once on the relay.
/// Headless is enforced at request-build time, so the hop never
/// changes visibility.
async fn transact(request: Value) -> Result<Value> {
    let cmd = request
        .get("cmd")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if let Some(path) = sticky_endpoint().await {
        match transact_path(&path, &request).await {
            Ok(value) => return Ok(value),
            Err(e) => {
                // Sticky endpoint died mid-session; forget it so the
                // next call re-resolves instead of failing forever.
                // Native-gap errs also clear sticky so the retry below
                // can hop to the relay for input verbs.
                let gap_retry = is_gap_verb(&cmd) && is_native_gap_err(&e);
                *live_store().lock().await = None;
                if !gap_retry {
                    return Err(e);
                }
                for candidate in endpoints() {
                    if candidate.path == path || candidate.transport == "native" {
                        continue;
                    }
                    if let Ok(value) = transact_path(&candidate.path, &request).await {
                        return Ok(value);
                    }
                }
                return Err(e);
            }
        }
    }
    let first = endpoint();
    match transact_path(&first.path, &request).await {
        Ok(value) => {
            remember_live(first.path.clone()).await;
            Ok(value)
        }
        Err(first_err) => {
            // Gap fallback: native M1 is alive but lacks input verbs
            // (deterministic err message, no extra probe roundtrip).
            // Anything else (dead socket, real page error) returns
            // immediately so relay state never mixes silently.
            let gap = first.transport == "native"
                && is_gap_verb(&cmd)
                && is_native_gap_err(&first_err);
            if gap {
                for candidate in endpoints() {
                    if candidate.path == first.path || candidate.transport == "native" {
                        continue;
                    }
                    if let Ok(value) = transact_path(&candidate.path, &request).await {
                        return Ok(value);
                    }
                }
            }
            Err(first_err)
        }
    }
}

/// Verbs the native M1 daemon will not implement yet: real input events.
/// Everything else either exists natively or is self-contained enough
/// that the daemon's own err is the honest answer.
pub(crate) fn is_gap_verb(cmd: &str) -> bool {
    matches!(
        cmd,
        "click" | "type" | "fill_form" | "press" | "paste" | "upload" | "drop_file" | "scroll"
    )
}

async fn transact_path(path: &PathBuf, request: &Value) -> Result<Value> {
    let stream = UnixStream::connect(path).await.with_context(|| {
        format!(
            "hwatu daemon not reachable at {} (start it with `hwatu ping`, or set HWATU_SOCKET)",
            path.display()
        )
    })?;
    let (read_half, mut write_half) = stream.into_split();
    let mut line = serde_json::to_string(&request)?;
    line.push('\n');
    write_half.write_all(line.as_bytes()).await?;

    let mut reader = BufReader::new(read_half);
    let mut response = String::new();
    let n = tokio::time::timeout(Duration::from_secs(120), reader.read_line(&mut response))
        .await
        .map_err(|_| anyhow!("hwatu request timed out after 120s"))??;
    if n == 0 {
        bail!("hwatu daemon closed the connection without replying");
    }
    let value: Value = serde_json::from_str(response.trim())
        .with_context(|| format!("invalid hwatu response: {}", response.trim()))?;
    if value.get("status").and_then(Value::as_str) == Some("err") {
        let message = value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown hwatu error");
        bail!("hwatu: {message}");
    }
    Ok(value)
}

/// True when a daemon is answering right now.
pub async fn daemon_alive() -> bool {
    first_answering().await.is_some()
}

async fn ping_path(path: &PathBuf) -> Result<Value> {
    transact_path(path, &json!({"cmd": "ping"})).await
}

/// First endpoint that answers a ping, in preference order.
async fn first_answering() -> Option<Endpoint> {
    for candidate in endpoints() {
        if ping_path(&candidate.path).await.is_ok() {
            return Some(candidate);
        }
    }
    None
}

/// Spawn the daemon if no socket answers. On macOS the native
/// launchd service is kickstarted first (it owns the preferred
/// socket); otherwise the hwatu CLI spawns the Linux daemon.
/// Returns a human-readable setup note.
pub async fn ensure_daemon() -> Result<Option<String>> {
    if daemon_alive().await {
        return Ok(None);
    }
    // A remembered endpoint whose socket is gone is stale (daemon
    // restart drops in-memory windows); forget it so resolution runs fresh.
    *live_store().lock().await = None;
    #[cfg(target_os = "macos")]
    {
        let _ = tokio::process::Command::new("launchctl")
            .arg("kickstart")
            .arg("-k")
            .arg(format!(
                "gui/{}/com.jcode.hwatu-mac",
                unsafe { libc::geteuid() }
            ))
            .output()
            .await;
        for _ in 0..20 {
            if daemon_alive().await {
                return Ok(Some("started hwatu-mac native daemon".to_string()));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    let bin = std::env::var("HWATU_BIN").unwrap_or_else(|_| "hwatu".to_string());
    let output = tokio::process::Command::new(&bin)
        .arg("ping")
        .output()
        .await
        .with_context(|| format!("`{bin}` not runnable; install hwatu or set HWATU_BIN"))?;
    if !output.status.success() {
        bail!(
            "`{bin} ping` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    // The CLI auto-spawns the daemon; give the socket a moment.
    for _ in 0..20 {
        if daemon_alive().await {
            return Ok(Some("started hwatu daemon".to_string()));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!("hwatu daemon did not come up after `{bin} ping`");
}

fn opt_u64(v: &Option<i64>) -> Option<u64> {
    v.and_then(|n| u64::try_from(n).ok())
}

/// Map a browser-tool action + input to one hwatu wire request.
/// Returns `(request, title)`. Actions the daemon has no verb for
/// return an error naming the closest verb rather than pretending.
pub fn hwatu_request(
    action: &str,
    input: &super::browser::BrowserInput,
) -> Result<(Value, String)> {
    let id = opt_u64(&input.window_id).or(opt_u64(&input.tab_id));
    let timeout_ms = input.timeout_ms.and_then(|t| u64::try_from(t).ok());
    let mut req = Map::new();
    let title: String;
    match action {
        "open" | "new_tab" => {
            req.insert("cmd".into(), json!("open"));
            if let Some(url) = &input.url {
                req.insert("url".into(), json!(url));
            }
            // Headless invariant: the agent tool can never open a
            // focus-stealing window, regardless of params.
            force_headless(&mut req);
            if let Ok(profile) = std::env::var("HWATU_PROFILE") {
                if !profile.trim().is_empty() {
                    req.insert("profile".into(), json!(profile));
                }
            }
            title = format!("open {}", input.url.as_deref().unwrap_or("(blank)"));
        }
        "goto" => {
            req.insert("cmd".into(), json!("navigate"));
            req.insert(
                "url".into(),
                json!(
                    input
                        .url
                        .as_deref()
                        .ok_or_else(|| anyhow!("goto needs url"))?
                ),
            );
            if let Some(id) = id {
                req.insert("id".into(), json!(id));
            }
            if let Some(t) = timeout_ms {
                req.insert("timeout_ms".into(), json!(t));
            }
            title = format!("goto {}", input.url.as_deref().unwrap_or_default());
        }
        "list_tabs" => {
            req.insert("cmd".into(), json!("list"));
            title = "windows".into();
        }
        "select_tab" | "get_active_tab" => {
            // Window-per-page: selection is just remembering the id;
            // report the window list so the agent can pick.
            req.insert("cmd".into(), json!("list"));
            title = "windows".into();
        }
        "list_frames" => {
            req.insert("cmd".into(), json!("list_frames"));
            if let Some(id) = id {
                req.insert("id".into(), json!(id));
            }
            title = "frames".into();
        }
        "snapshot" | "interactables" => {
            req.insert("cmd".into(), json!("snapshot"));
            if let Some(id) = id {
                req.insert("id".into(), json!(id));
            }
            req.insert("rect".into(), json!(action == "interactables"));
            title = action.to_string();
        }
        "get_content" => {
            req.insert("cmd".into(), json!("get_content"));
            if let Some(id) = id {
                req.insert("id".into(), json!(id));
            }
            let format = match input.format.as_deref() {
                Some("html") => "html",
                Some("title") => "title",
                Some("links") => "links",
                _ => "text",
            };
            req.insert("format".into(), json!(format));
            if let Some(selector) = &input.selector {
                req.insert("selector".into(), json!(selector));
            }
            title = format!("content ({format})");
        }
        "click" => {
            req.insert("cmd".into(), json!("click"));
            if let Some(id) = id {
                req.insert("id".into(), json!(id));
            }
            req.insert(
                "selector".into(),
                json!(
                    input
                        .selector
                        .as_deref()
                        .ok_or_else(|| anyhow!("click needs selector"))?
                ),
            );
            if let Some(contains) = &input.contains {
                req.insert("contains".into(), json!(contains));
            }
            title = format!("click {}", input.selector.as_deref().unwrap_or_default());
        }
        "type" => {
            req.insert("cmd".into(), json!("type"));
            if let Some(id) = id {
                req.insert("id".into(), json!(id));
            }
            req.insert(
                "selector".into(),
                json!(
                    input
                        .selector
                        .as_deref()
                        .ok_or_else(|| anyhow!("type needs selector"))?
                ),
            );
            req.insert(
                "text".into(),
                json!(
                    input
                        .text
                        .as_deref()
                        .ok_or_else(|| anyhow!("type needs text"))?
                ),
            );
            req.insert("clear".into(), json!(!input.clear.unwrap_or(false)));
            if input.submit.unwrap_or(false) {
                req.insert("enter".into(), json!(true));
            }
            title = format!("type into {}", input.selector.as_deref().unwrap_or_default());
        }
        "fill_form" | "select" => {
            req.insert("cmd".into(), json!("fill_form"));
            if let Some(id) = id {
                req.insert("id".into(), json!(id));
            }
            let fields = input
                .fields
                .as_ref()
                .ok_or_else(|| anyhow!("fill_form needs fields"))?;
            req.insert("fields".into(), json!(fields));
            if input.submit.unwrap_or(false) {
                req.insert("submit".into(), json!(true));
            }
            title = format!("fill {} field(s)", fields.len());
        }
        "eval" => {
            req.insert("cmd".into(), json!("eval"));
            if let Some(id) = id {
                req.insert("id".into(), json!(id));
            }
            req.insert(
                "js".into(),
                json!(
                    input
                        .script
                        .as_deref()
                        .ok_or_else(|| anyhow!("eval needs script"))?
                ),
            );
            if let Some(t) = timeout_ms {
                req.insert("timeout_ms".into(), json!(t));
            }
            title = "eval".into();
        }
        "wait" => {
            match &input.selector {
                Some(selector) => {
                    req.insert("cmd".into(), json!("expect"));
                    req.insert("selector".into(), json!(selector));
                    if let Some(contains) = &input.contains {
                        req.insert("contains".into(), json!(contains));
                    }
                }
                None => {
                    req.insert("cmd".into(), json!("wait_load"));
                }
            }
            if let Some(id) = id {
                req.insert("id".into(), json!(id));
            }
            if let Some(t) = timeout_ms {
                req.insert("timeout_ms".into(), json!(t));
            }
            title = "wait".into();
        }
        "screenshot" => {
            req.insert("cmd".into(), json!("screenshot"));
            if let Some(id) = id {
                req.insert("id".into(), json!(id));
            }
            req.insert("data".into(), json!(true));
            title = "screenshot".into();
        }
        "console" => {
            req.insert("cmd".into(), json!("console"));
            if let Some(id) = id {
                req.insert("id".into(), json!(id));
            }
            if input.clear.unwrap_or(false) {
                req.insert("clear".into(), json!(true));
            }
            if let Some(limit) = input.limit {
                if let Ok(n) = u64::try_from(limit) {
                    req.insert("limit".into(), json!(n));
                }
            }
            title = "console".into();
        }
        "net" => {
            req.insert("cmd".into(), json!("net"));
            if let Some(id) = id {
                req.insert("id".into(), json!(id));
            }
            if input.clear.unwrap_or(false) {
                req.insert("clear".into(), json!(true));
            }
            if let Some(limit) = input.limit {
                if let Ok(n) = u64::try_from(limit) {
                    req.insert("limit".into(), json!(n));
                }
            }
            title = "net".into();
        }
        "scroll" => {
            req.insert("cmd".into(), json!("scroll"));
            if let Some(id) = id {
                req.insert("id".into(), json!(id));
            }
            if let Some(selector) = &input.selector {
                req.insert("selector".into(), json!(selector));
            }
            match input.position.as_deref() {
                Some("top") => {
                    req.insert("to_y".into(), json!(0.0));
                }
                Some("bottom") => {
                    req.insert("to_y".into(), json!(1e9));
                }
                _ => {
                    if let Some(to) = &input.scroll_to {
                        if let Some(y) = to.y {
                            req.insert("to_y".into(), json!(y));
                        }
                    } else {
                        req.insert("by_pages".into(), json!(1.0));
                    }
                }
            }
            title = "scroll".into();
        }
        "upload" => {
            req.insert("cmd".into(), json!("upload"));
            if let Some(id) = id {
                req.insert("id".into(), json!(id));
            }
            req.insert(
                "selector".into(),
                json!(
                    input
                        .selector
                        .as_deref()
                        .ok_or_else(|| anyhow!("upload needs selector"))?
                ),
            );
            req.insert(
                "path".into(),
                json!(
                    input
                        .path
                        .as_deref()
                        .ok_or_else(|| anyhow!("upload needs path"))?
                ),
            );
            title = "upload".into();
        }
        "press" => {
            req.insert("cmd".into(), json!("press"));
            if let Some(id) = id {
                req.insert("id".into(), json!(id));
            }
            let key = input
                .key
                .as_deref()
                .ok_or_else(|| anyhow!("press needs key"))?;
            req.insert("key".into(), json!(normalize_press_key(key)?));
            title = format!("press {key}");
        }
        "provider_command" => {
            // Raw escape hatch: provider_action names the hwatu cmd,
            // params carries the wire fields verbatim. This exposes
            // everything else (check, diff, motion, seek, expect,
            // resize, console, fork, try_until, scout, auth_context,
            // fill_login, handoff, ...) without schema churn.
            let cmd = input
                .provider_action
                .as_deref()
                .ok_or_else(|| anyhow!("provider_command needs provider_action"))?;
            // Headless invariant: raw verbs cannot smuggle a visible
            // open or a focus grab through the escape hatch.
            reject_focus_stealing(cmd)?;
            req.insert("cmd".into(), json!(cmd));
            if let Some(Value::Object(params)) = &input.params {
                for (k, v) in params {
                    // Never let params override the visibility invariant.
                    if cmd == "open" && k == "mode" {
                        continue;
                    }
                    // Queued hand-off is focus-safe; `now` materializes.
                    if cmd == "handoff" && k == "now" {
                        bail!("hwatu: handoff with now=true would steal focus; queue it instead and use `hwatu focus` from a human shell.");
                    }
                    req.insert(k.clone(), v.clone());
                }
            }
            if cmd == "open" {
                force_headless(&mut req);
            }
            // Nested verbs ride inside batch/try_until params using daemon
            // cmd names. The daemon re-validates, but fail fast here with
            // a headless-specific error instead of a roundtrip.
            if cmd == "batch" {
                sanitize_nested(&mut req, "actions")?;
            }
            if cmd == "try_until" {
                sanitize_nested(&mut req, "alternatives")?;
            }
            title = format!("hwatu {cmd}");
        }
        other => bail!(
            "action {other:?} has no hwatu mapping; use provider_command with a raw hwatu verb"
        ),
    }
    Ok((Value::Object(req), title))
}

/// Map the wire key names jcode's press action uses onto hwatu's.
fn normalize_press_key(key: &str) -> Result<String> {
    let normalized = match key.to_ascii_lowercase().as_str() {
        "tab" => "tab",
        "enter" | "return" => "enter",
        "escape" | "esc" => "escape",
        "arrowleft" | "left" => "arrowleft",
        "arrowright" | "right" => "arrowright",
        other => bail!(
            "hwatu press supports Tab/Enter/Escape/ArrowLeft/ArrowRight, not {other:?}"
        ),
    };
    Ok(normalized.to_string())
}

/// Execute one action against the daemon and render the tool output.
pub async fn execute(
    action: &str,
    input: &super::browser::BrowserInput,
    _ctx: &ToolContext,
) -> Result<ToolOutput> {
    let (request, title) = hwatu_request(action, input)?;
    let response = transact(request).await?;

    // Screenshot: bytes come back inline; save + attach as an image.
    if action == "screenshot" {
        if let Some(data) = response.get("data").and_then(Value::as_str) {
            let bytes = STANDARD
                .decode(data)
                .context("hwatu returned invalid screenshot base64")?;
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!("jcode-hwatu-{ts}.png"));
            tokio::fs::write(&path, &bytes).await.ok();
            return Ok(ToolOutput::new(format!("screenshot: {}", path.display()))
                .with_title(title)
                .with_labeled_image(
                    "image/png",
                    data.to_string(),
                    format!("hwatu screenshot: {}", path.display()),
                ));
        }
    }

    let body = render_response(action, &response);
    Ok(ToolOutput::new(body)
        .with_title(title)
        .with_metadata(response))
}

fn render_response(action: &str, response: &Value) -> String {
    // hwatu responses put the payload under `value`, `window`, or
    // `windows`; surface the most agent-legible form.
    if let Some(value) = response.get("value") {
        if action == "get_content" {
            if let Some(content) = value.get("content").and_then(Value::as_str) {
                return content.to_string();
            }
        }
        return serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    }
    if let Some(windows) = response.get("windows") {
        return serde_json::to_string_pretty(windows).unwrap_or_default();
    }
    if let Some(window) = response.get("window") {
        return serde_json::to_string_pretty(window).unwrap_or_default();
    }
    serde_json::to_string_pretty(response).unwrap_or_else(|_| response.to_string())
}

/// Status summary for `action: "status"`.
pub async fn status() -> Result<ToolOutput> {
    let preferred = endpoint();
    // Single pass: the first answering endpoint wins, so status costs
    // one ping per candidate instead of pinging everything twice.
    let live = first_answering().await;
    let alive = live.is_some();
    let shown = live.as_ref().unwrap_or(&preferred);
    let bin = std::env::var("HWATU_BIN").unwrap_or_else(|_| "hwatu".to_string());
    let binary_installed = which_ok(&bin).await;
    let metadata = json!({
        "backend": "hwatu",
        "daemon_alive": alive,
        "binary_installed": binary_installed,
        "socket": shown.path.display().to_string(),
        "transport": shown.transport,
        "device": device(),
        "headless": true,
        "ready": alive || binary_installed,
    });
    let body = if alive {
        format!(
            "hwatu daemon is running (headless, focus-safe). device={} transport={}.",
            device(),
            shown.transport
        )
    } else if binary_installed {
        "hwatu installed; daemon will auto-start on first use.".to_string()
    } else {
        "hwatu not found. Install it (https://github.com/hongnoul/hwatu) or set HWATU_BIN/HWATU_SOCKET.".to_string()
    };
    Ok(ToolOutput::new(body)
        .with_title("hwatu status")
        .with_metadata(metadata))
}

async fn which_ok(bin: &str) -> bool {
    tokio::process::Command::new(bin)
        .arg("--version")
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false)
}

// Tiny FFI shim mirroring hwatu-ipc's, so this module needs no new deps.
mod libc {
    unsafe extern "C" {
        pub fn geteuid() -> u32;
    }
}
