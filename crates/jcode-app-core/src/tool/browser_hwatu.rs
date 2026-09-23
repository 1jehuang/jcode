//! Hwatu browser provider: drives the hwatu daemon (headless WebKit)
//! over its newline-delimited JSON Unix socket. No focus is ever
//! stolen: hwatu windows are headless by construction, and promotion
//! to a visible window only happens through hwatu's own handoff
//! machinery when a human factor is genuinely required.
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
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// Where the hwatu daemon listens. Mirrors hwatu-ipc's resolution:
/// `HWATU_SOCKET` overrides, then `$XDG_RUNTIME_DIR/hwatu.sock`, then
/// the uid-scoped tmp path.
pub fn socket_path() -> PathBuf {
    if let Ok(path) = std::env::var("HWATU_SOCKET") {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir).join("hwatu.sock");
    }
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/tmp/hwatu-{uid}.sock"))
}

/// One request/response roundtrip on a fresh connection.
async fn transact(request: Value) -> Result<Value> {
    let path = socket_path();
    let stream = UnixStream::connect(&path).await.with_context(|| {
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
    transact(json!({"cmd": "ping"})).await.is_ok()
}

/// Spawn the daemon via the hwatu CLI if the socket is dead and the
/// binary exists. Returns a human-readable setup note.
pub async fn ensure_daemon() -> Result<Option<String>> {
    if daemon_alive().await {
        return Ok(None);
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
            req.insert("mode".into(), json!("headless"));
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
            // everything else (check, diff, fork, try_until, scout,
            // auth_context, fill_login, handoff, ...) without schema
            // churn.
            let cmd = input
                .provider_action
                .as_deref()
                .ok_or_else(|| anyhow!("provider_command needs provider_action"))?;
            req.insert("cmd".into(), json!(cmd));
            if let Some(Value::Object(params)) = &input.params {
                for (k, v) in params {
                    req.insert(k.clone(), v.clone());
                }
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
    let alive = daemon_alive().await;
    let bin = std::env::var("HWATU_BIN").unwrap_or_else(|_| "hwatu".to_string());
    let binary_installed = which_ok(&bin).await;
    let metadata = json!({
        "backend": "hwatu",
        "daemon_alive": alive,
        "binary_installed": binary_installed,
        "socket": socket_path().display().to_string(),
        "ready": alive || binary_installed,
    });
    let body = if alive {
        "hwatu daemon is running (headless, focus-safe).".to_string()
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
