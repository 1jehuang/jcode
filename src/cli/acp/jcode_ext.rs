//! Purpose: Implement the opt-in `_jcode/*` ACP extension (docs/acp-jcode-extension.md):
//! mid-turn steering, subagents, background tasks, rate limits and account usage.
//! Invariants: Notifications reach only clients that opted in during `initialize`;
//! a steer accepted by `_jcode/steer` is always reported as injected, run as a
//! follow-up turn inside the same `session/prompt`, or cancelled.
//! Outbound module/file tree:
//! src/cli/acp/jcode_ext.rs
//! ├── src/cli/acp.rs
//! ├── crates/jcode-base/src/message/notifications.rs
//! └── external: serde_json [runtime]
//! Inbound consuming file tree:
//! src/cli/acp/jcode_ext.rs
//! └── src/cli/acp.rs
use super::*;
use crate::protocol::{AccountUsageSnapshot, SwarmMemberStatus};

pub(super) const STEER: &str = "steer";
pub(super) const SUBAGENTS: &str = "subagents";
pub(super) const BACKGROUND_TASKS: &str = "background_tasks";
pub(super) const USAGE: &str = "usage";
const EXTENSIONS: [&str; 4] = [STEER, SUBAGENTS, BACKGROUND_TASKS, USAGE];
const VERSION: u64 = 1;

/// Tool names whose call runs a subagent: jcode's `/subagent` and Claude Code's Task/Agent.
/// Matched ignoring case, like the event mapper's tool kinds, so both name the same call.
const SUBAGENT_TOOLS: [&str; 3] = ["subagent", "Task", "Agent"];

fn is_subagent_tool(name: &str) -> bool {
    SUBAGENT_TOOLS
        .iter()
        .any(|tool| tool.eq_ignore_ascii_case(name))
}

/// Announce the extension under `agentCapabilities._meta.jcode`, next to any
/// profile metadata already there.
pub(super) fn announce(capabilities: &mut Value, profile: AcpProfile) {
    let meta = capabilities
        .as_object_mut()
        .unwrap()
        .entry("_meta")
        .or_insert_with(|| json!({}));
    let jcode = meta
        .as_object_mut()
        .unwrap()
        .entry("jcode")
        .or_insert_with(|| json!({"profile": profile.as_str()}));
    let jcode = jcode.as_object_mut().unwrap();
    jcode.insert("extensionVersion".into(), json!(VERSION));
    let list = jcode.entry("extensions").or_insert_with(|| json!([]));
    if let Some(list) = list.as_array_mut() {
        list.extend(EXTENSIONS.iter().map(|name| json!(name)));
    }
}

/// Extensions the client listed in `clientCapabilities._meta.jcode.extensions`.
pub(super) fn opted_in(params: &Value) -> Vec<String> {
    params
        .pointer("/clientCapabilities/_meta/jcode/extensions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|name| EXTENSIONS.contains(name))
        .map(str::to_owned)
        .collect()
}

pub(super) struct PendingSteer {
    client_id: String,
    request_id: u64,
    content: String,
    images: Vec<(String, String)>,
}

/// Steering state of one `session/prompt`. The async lock is held while a steer
/// is written, so a turn never closes between a steer's admission and its send.
#[derive(Default)]
pub(super) struct SteerState {
    open: bool,
    turns: Vec<u64>,
    pending: Vec<PendingSteer>,
    cancel_id: Option<u64>,
}

#[derive(Default)]
pub(super) struct SessionExt {
    pub(super) steer: Mutex<SteerState>,
    observer: std::sync::Mutex<Observer>,
}

#[derive(Default)]
struct Observer {
    /// Subagent tool calls in flight: call id -> (tool name, streamed input).
    tools: HashMap<String, (String, String)>,
    /// Last subagent record sent per swarm member, to send only changes.
    members: HashMap<String, Value>,
    /// Claude Code agents launched in the background: agentId -> (call id, tool name).
    /// They finish as a background task with the same id.
    background_agents: HashMap<String, (String, String)>,
}

/// One notification: the extension that gates it, its method and params.
type Note = (&'static str, &'static str, Value);

impl SessionExt {
    /// Whether this session reported `child` as one of its swarm workers.
    pub(super) fn reports_worker(&self, child: &str) -> bool {
        self.observer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .members
            .contains_key(child)
    }

    /// Derive subagent and background-task notifications from one daemon event.
    pub(super) fn observe(&self, session_id: &str, event: &ServerEvent) -> Vec<Note> {
        let mut observer = self.observer.lock().unwrap_or_else(|e| e.into_inner());
        match event {
            ServerEvent::ToolStart { id, name } if is_subagent_tool(name) => {
                observer
                    .tools
                    .insert(id.clone(), (name.clone(), String::new()));
                vec![]
            }
            ServerEvent::ToolInput {
                id: Some(id),
                delta,
            } => {
                if let Some((_, input)) = observer.tools.get_mut(id) {
                    input.push_str(delta);
                }
                vec![]
            }
            ServerEvent::ToolExec { id, .. } => {
                let Some((name, input)) = observer.tools.get(id) else {
                    return vec![];
                };
                let input: Value = serde_json::from_str(input).unwrap_or(Value::Null);
                let title = ["description", "subagent_type"]
                    .iter()
                    .find_map(|key| input[key].as_str())
                    .unwrap_or("Subagent");
                let mut params = json!({"sessionId":session_id,"subagentId":id,"source":"tool",
                    "toolName":name,"parentToolCallId":id,"title":title,"status":"running"});
                copy_str(&input, "prompt", &mut params, "prompt");
                copy_str(&input, "subagent_type", &mut params, "agentType");
                copy_str(&input, "model", &mut params, "model");
                vec![(SUBAGENTS, "_jcode/subagent", params)]
            }
            ServerEvent::ToolDone {
                id, output, error, ..
            } => {
                let Some((name, _)) = observer.tools.remove(id) else {
                    return vec![];
                };
                // A background launch only acknowledges the start; the agent keeps running.
                if error.is_none()
                    && let Some(agent) = async_agent_id(output)
                {
                    observer
                        .background_agents
                        .insert(agent.to_owned(), (id.clone(), name));
                    return vec![];
                }
                let status = if error.is_some() {
                    "failed"
                } else {
                    "completed"
                };
                let mut params = json!({"sessionId":session_id,"subagentId":id,"source":"tool",
                    "toolName":name,"parentToolCallId":id,"status":status,
                    "result":subagent_report(output)});
                if let Some(error) = error {
                    params["error"] = json!(error);
                }
                vec![(SUBAGENTS, "_jcode/subagent", params)]
            }
            ServerEvent::SwarmStatus { members } => {
                let mut notes: Vec<Note> = members
                    .iter()
                    .filter(|m| {
                        m.session_id != session_id
                            && m.report_back_to_session_id.as_deref() == Some(session_id)
                    })
                    .filter_map(|member| {
                        let params = swarm_subagent(session_id, member);
                        let last = observer.members.get(&member.session_id);
                        (last != Some(&params)).then(|| {
                            observer
                                .members
                                .insert(member.session_id.clone(), params.clone());
                            (SUBAGENTS, "_jcode/subagent", params)
                        })
                    })
                    .collect();
                // A stopped worker leaves the swarm without a last status. Only a
                // snapshot of this session's own swarm (it lists this session)
                // shows who left: an idle worker finished, a busy one was cancelled.
                if members.iter().any(|m| m.session_id == session_id) {
                    let gone: Vec<String> = observer
                        .members
                        .keys()
                        .filter(|id| !members.iter().any(|m| &m.session_id == *id))
                        .cloned()
                        .collect();
                    for id in gone {
                        let Some(mut params) = observer.members.remove(&id) else {
                            continue;
                        };
                        let status = if params["status"] == "idle" {
                            "completed"
                        } else {
                            "cancelled"
                        };
                        params["status"] = json!(status);
                        params["rawStatus"] = json!("removed");
                        if let Some(detail) =
                            params.as_object_mut().and_then(|p| p.remove("progress"))
                        {
                            params["result"] = detail;
                        }
                        notes.push((SUBAGENTS, "_jcode/subagent", params));
                    }
                }
                notes
            }
            ServerEvent::Notification { message, .. } => {
                let Some(task) = background_task(session_id, message) else {
                    return vec![];
                };
                let mut notes = Vec::new();
                let status = task["status"].as_str().unwrap_or_default();
                if matches!(status, "completed" | "failed")
                    && let Some((call, name)) = task["taskId"]
                        .as_str()
                        .and_then(|agent| observer.background_agents.remove(agent))
                {
                    let mut params = json!({"sessionId":session_id,"subagentId":call,
                        "source":"tool","toolName":name,"parentToolCallId":call,"status":status});
                    if let Some(preview) = task["outputPreview"].as_str() {
                        params["result"] = json!(subagent_report(preview));
                    }
                    if let Some(failure) = task["failureSummary"].as_str() {
                        params["error"] = json!(failure);
                    }
                    notes.push((SUBAGENTS, "_jcode/subagent", params));
                }
                notes.push((BACKGROUND_TASKS, "_jcode/background_task", task));
                notes
            }
            _ => vec![],
        }
    }
}

/// The agentId in Claude Code's acknowledgement of an `Agent` launched in the
/// background ("Async agent launched successfully. ... agentId: <id> ...").
fn async_agent_id(output: &str) -> Option<&str> {
    if !output.starts_with("Async agent launched successfully.") {
        return None;
    }
    output
        .lines()
        .find_map(|line| line.strip_prefix("agentId: "))
        .and_then(|rest| rest.split_whitespace().next())
}

/// The subagent's own report from a Claude Code `Agent`/`Task` result. Claude
/// Code wraps it for the parent model: a tools-used note, a hand-back frame
/// that indents each report line by two spaces, and agentId and usage
/// trailers. Unwrapped the way T3's Claude adapter does
/// (`claudeSubagentResultText`); anything else is returned as it is. Only the
/// notification changes: the parent model got Claude Code's own copy.
fn subagent_report(output: &str) -> String {
    const NOTE: (&str, &str) = (
        "<tools-used-before-summary>",
        "</tools-used-before-summary>",
    );
    const FRAME: &str = "[Subagent hand-back] The text below is the final report of a subagent ";
    let mut text = output;
    if let Some((note, rest)) = text
        .trim_start()
        .strip_prefix(NOTE.0)
        .and_then(|rest| rest.split_once(NOTE.1))
        && !note.contains('<')
    {
        text = rest.trim_start();
    }
    // `<usage>…</usage>` closes the result, the agentId line comes before it.
    if let Some(start) = text.rfind("<usage>")
        && (start == 0 || text[..start].ends_with('\n'))
        && text[start + 7..]
            .trim_end()
            .strip_suffix("</usage>")
            .is_some_and(|body| !body.contains('<'))
    {
        text = text[..start].strip_suffix('\n').unwrap_or(&text[..start]);
    }
    let trimmed = text.trim_end();
    let (head, last) = trimmed.rsplit_once('\n').unwrap_or(("", trimmed));
    if let Some(agent) = last
        .strip_prefix("agentId: ")
        .and_then(|rest| rest.split_once(' '))
        .map(|(agent, _)| agent)
        && last.contains(&format!("(use SendMessage with to: '{agent}'"))
        && last.ends_with(')')
    {
        text = head;
    }
    let Some(report) = text
        .strip_prefix(FRAME)
        .and_then(|rest| rest.split_once('\n'))
        .filter(|(frame, _)| frame.ends_with(" The report follows:"))
        .map(|(_, report)| report)
    else {
        return text.to_string();
    };
    report
        .split('\n')
        .map(|line| line.strip_prefix("  ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

fn copy_str(from: &Value, key: &str, to: &mut Value, as_key: &str) {
    if let Some(value) = from[key].as_str().filter(|v| !v.is_empty()) {
        to[as_key] = json!(value);
    }
}

/// Swarm status words collapsed to the lifecycle T3 renders.
fn subagent_status(raw: &str) -> &'static str {
    match raw {
        "completed" | "done" => "completed",
        "failed" | "crashed" => "failed",
        "stopped" | "cancelled" | "closed" | "disconnected" => "cancelled",
        "ready" | "idle" => "idle",
        _ => "running",
    }
}

/// Only fields that change with the member's lifecycle, so the 5-second status
/// refresh does not resend an unchanged member.
fn swarm_subagent(session_id: &str, m: &SwarmMemberStatus) -> Value {
    let title = m
        .task_label
        .as_deref()
        .or(m.friendly_name.as_deref())
        .unwrap_or("Subagent");
    // T3 shows detail as progress while running and as the result once terminal.
    let status = subagent_status(&m.status);
    let mut params = json!({"sessionId":session_id,"subagentId":m.session_id,"source":"swarm",
        "childSessionId":m.session_id,"title":title,"status":status,
        "rawStatus":m.status});
    let detail_key = if matches!(status, "running" | "idle") {
        "progress"
    } else {
        "result"
    };
    let fields = [
        ("name", m.friendly_name.as_deref()),
        (detail_key, m.detail.as_deref()),
        ("role", m.role.as_deref()),
        ("model", m.runtime.model.as_deref()),
        ("provider", m.runtime.provider.as_deref()),
    ];
    for (key, value) in fields {
        if let Some(value) = value {
            params[key] = json!(value);
        }
    }
    if let Some((done, total)) = m.todo_progress {
        params["todoProgress"] = json!({"completed": done, "total": total});
    }
    params
}

/// Parse jcode's background-task notification text (the same parsers the TUI
/// uses) into a structured `_jcode/background_task` update.
fn background_task(session_id: &str, message: &str) -> Option<Value> {
    use crate::message::{
        parse_background_task_notification_markdown as finished,
        parse_background_task_progress_notification_markdown as progress,
        parse_background_task_started_notification_markdown as started,
    };
    if let Some(task) = started(message) {
        return Some(
            json!({"sessionId":session_id,"taskId":task.task_id,"status":"running",
            "kind":task_kind(&task.label),"label":task.label}),
        );
    }
    if let Some(task) = progress(message) {
        let label = task.display_name.unwrap_or_else(|| task.tool_name.clone());
        return Some(
            json!({"sessionId":session_id,"taskId":task.task_id,"status":"running",
            "kind":task_kind(&task.tool_name),"label":label,"toolName":task.tool_name,
            "progress":{"percent":task.percent,"summary":task.summary}}),
        );
    }
    let task = finished(message)?;
    let label = task.display_name.unwrap_or_else(|| task.tool_name.clone());
    // A superseded task was replaced by a newer one; it is finished, not failed.
    let status = match task.status.to_ascii_lowercase().as_str() {
        s if s.contains("fail") => "failed",
        s if s.contains("running") => "running",
        _ => "completed",
    };
    let exit_code = task
        .exit_label
        .strip_prefix("exit ")
        .and_then(|code| code.parse::<i64>().ok());
    Some(
        json!({"sessionId":session_id,"taskId":task.task_id,"status":status,
        "kind":task_kind(&task.tool_name),"label":label,
        "toolName":task.tool_name,"durationSecs":task.duration.trim_end_matches('s').parse::<f64>().ok(),
        "exitCode":exit_code,"failureSummary":task.failure_summary,"outputPreview":task.preview}),
    )
}

/// T3's background roster kind, from a tool name or a Claude Code "kind: what" label.
fn task_kind(name: &str) -> &'static str {
    let name = name
        .split(':')
        .next()
        .unwrap_or(name)
        .trim()
        .trim_matches('`');
    match name {
        "bash" | "shell" | "selfdev" => "command",
        "monitor" => "monitor",
        "subagent" | "teammate" | "cloud session" => "subagent",
        _ => "background_task",
    }
}

/// Account usage in the shape of `_jcode/account_usage`.
pub(super) fn account_usage(event: &ServerEvent) -> Option<Value> {
    let ServerEvent::AccountUsage {
        anthropic,
        openai,
        cli_accounts,
        ..
    } = event
    else {
        return None;
    };
    let mut accounts: Vec<Value> = anthropic
        .iter()
        .map(|a| ("anthropic", a))
        .chain(openai.iter().map(|a| ("openai", a)))
        .map(|(provider, a)| usage_account(provider, a))
        .collect();
    // Provider CLIs' own logins (Claude Code), already in the account shape.
    accounts.extend(
        cli_accounts
            .iter()
            .filter_map(|a| serde_json::to_value(a).ok()),
    );
    let checked_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    Some(json!({"checkedAt": checked_at, "accounts": accounts}))
}

fn usage_account(provider: &str, a: &AccountUsageSnapshot) -> Value {
    let percent = |ratio: f32| (f64::from(ratio) * 1000.0).round() / 10.0;
    let mut windows = Vec::new();
    // The legacy slots share one reset time, which belongs to the primary window.
    if let Some(ratio) = a.five_hour_ratio {
        windows.push(
            json!({"id":"primary","kind":"session","windowDurationMins":300,
            "label":a.primary_label.as_deref().unwrap_or("5h"),"usedPercent":percent(ratio),
            "resetsAt":a.resets_at}),
        );
    }
    if let Some(ratio) = a.seven_day_ratio {
        windows.push(
            json!({"id":"secondary","kind":"weekly","windowDurationMins":10080,
            "label":a.secondary_label.as_deref().unwrap_or("7d"),"usedPercent":percent(ratio)}),
        );
    }
    windows.extend(a.additional_windows.iter().map(|w| {
        let kind = if w.label.to_ascii_lowercase().contains("month") {
            "monthly"
        } else {
            "other"
        };
        json!({"id":w.label,"kind":kind,"label":w.label,"usedPercent":percent(w.usage_ratio),
            "resetsAt":w.resets_at})
    }));
    json!({"provider":provider,"label":a.label,"email":a.email,"exhausted":a.exhausted,
        "windows":windows,"error":a.error})
}

/// Ask the daemon for account usage on a one-shot connection, so the session's
/// event stream (owned by a running prompt) is never read concurrently.
pub(super) async fn fetch_account_usage() -> Result<Value> {
    let request = Request::AccountUsage {
        id: 1,
        recovery: false,
    };
    one_shot_request(&request, |event| match event {
        ServerEvent::Error { message, .. } => Some(Err(anyhow::anyhow!(message))),
        event => account_usage(&event).map(Ok),
    })
    .await
    .context("account usage request failed")
}

/// Send `request` on a connection of its own and return what `pick` makes of
/// the first reply it accepts, so no session's event stream is read twice.
async fn one_shot_request<T>(
    request: &Request,
    mut pick: impl FnMut(ServerEvent) -> Option<Result<T>>,
) -> Result<T> {
    let stream = crate::server::connect_socket(&crate::server::socket_path()).await?;
    let (reader, mut writer) = stream.into_split();
    let mut line = serde_json::to_string(request)?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    let mut reader = BufReader::new(reader);
    tokio::time::timeout(control::CONTROL_TIMEOUT, async {
        loop {
            line.clear();
            if reader.read_line(&mut line).await? == 0 {
                anyhow::bail!("Jcode daemon closed the connection");
            }
            let Ok(event) = serde_json::from_str::<ServerEvent>(&line) else {
                continue;
            };
            if let Some(result) = pick(event) {
                return result;
            }
        }
    })
    .await
    .context("Jcode daemon did not answer in time")?
}

/// `data` for a JSON-RPC error that ends a prompt, when the daemon classified
/// it as a usage or rate limit.
pub(super) fn rate_limit_data(
    retry_after_secs: Option<u64>,
    server_resumes: bool,
) -> Option<Value> {
    let retry = retry_after_secs?;
    let resets_at = chrono::Utc::now() + chrono::Duration::seconds(retry as i64);
    Some(json!({"jcode":{"kind":"usage_limit","retryAfterSecs":retry,
        "resetsAt":resets_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "serverResumes":server_resumes}}))
}

/// A worker's transcript, read live through the daemon as the worker itself
/// (`comm_read_context`, which only reads; its spawner is not necessarily a
/// coordinator that may read it). A worker still in its turn is busy, so the
/// read is retried until the turn ends. When the daemon cannot serve it (the
/// worker is gone), the session store has the transcript.
async fn worker_history(child: &str) -> Result<Vec<crate::protocol::HistoryMessage>> {
    let request = Request::CommReadContext {
        id: 1,
        session_id: child.into(),
        target_session: child.into(),
    };
    let deadline = tokio::time::Instant::now() + control::CONTROL_TIMEOUT;
    let live = loop {
        let reply = one_shot_request(&request, |event| match event {
            ServerEvent::CommContextHistory { messages, .. } => Some(Ok(Ok(messages))),
            ServerEvent::Error {
                message,
                retry_after_secs,
                ..
            } => Some(Ok(Err((message, retry_after_secs)))),
            _ => None,
        })
        .await;
        match reply {
            Ok(Err((_, Some(wait)))) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(std::time::Duration::from_secs(wait.max(1))).await;
            }
            Ok(Err((message, _))) => break Err(anyhow::anyhow!(message)),
            Ok(Ok(messages)) => break Ok(messages),
            Err(error) => break Err(error),
        }
    };
    match live {
        Ok(messages) => Ok(messages),
        Err(error) => {
            crate::logging::warn(&format!(
                "ACP: worker {child} transcript from the session store: {error:#}"
            ));
            let id = child.to_owned();
            tokio::task::spawn_blocking(move || stored_history(&id)).await?
        }
    }
}

/// A session's stored transcript, as the daemon would send it in `History`.
pub(super) fn stored_history(session_id: &str) -> Result<Vec<crate::protocol::HistoryMessage>> {
    let session = crate::session::Session::load(session_id)?;
    Ok(crate::session::render_messages(&session)
        .into_iter()
        .map(|message| crate::protocol::HistoryMessage {
            response_stats: None,
            role: message.role,
            content: message.content,
            tool_calls: (!message.tool_calls.is_empty()).then_some(message.tool_calls),
            tool_data: message.tool_data,
        })
        .collect())
}

impl AcpRuntime {
    /// Whether an attached session reported `child` as its swarm worker.
    pub(super) async fn is_reported_worker(&self, child: &str) -> bool {
        self.sessions
            .lock()
            .await
            .values()
            .any(|session| session.ext.reports_worker(child))
    }

    /// `session/load` (or resume) of a swarm worker: replay its transcript
    /// under its own id, read-only. Attaching would route the worker's tool
    /// approvals, environment and questions to this client, and a later
    /// `session/close` would interrupt it.
    pub(super) async fn replay_swarm_worker(
        &self,
        rpc_id: Value,
        child: String,
        replay: bool,
    ) -> Result<()> {
        match worker_history(&child).await {
            Ok(messages) => {
                if replay {
                    self.replay_history(&child, messages).await?;
                }
                self.write_result(rpc_id, json!({"_meta":{"jcode":{"readOnly":true}}}))
                    .await
            }
            Err(error) => {
                self.write_error_value(
                    rpc_id,
                    JSONRPC_SERVER_ERROR,
                    format!("No transcript for swarm worker '{child}': {error:#}"),
                )
                .await
            }
        }
    }

    pub(super) fn ext_enabled(&self, extension: &str) -> bool {
        self.jcode_ext
            .get()
            .is_some_and(|list| list.iter().any(|name| name == extension))
    }

    pub(super) async fn write_ext_notes(&self, notes: Vec<Note>) -> Result<()> {
        for (extension, method, params) in notes {
            if self.ext_enabled(extension) {
                self.write_notification(method, params).await?;
            }
        }
        Ok(())
    }

    /// Push account usage after session setup and after each turn. Best effort:
    /// a failed probe leaves T3's last good panel in place.
    pub(super) fn push_account_usage(&self, session_id: &str) {
        if !self.ext_enabled(USAGE) {
            return;
        }
        let runtime = self.clone();
        let session_id = session_id.to_owned();
        tokio::spawn(async move {
            match fetch_account_usage().await {
                Ok(mut usage) => {
                    usage["sessionId"] = json!(session_id);
                    let _ = runtime
                        .write_notification("_jcode/account_usage", usage)
                        .await;
                }
                Err(error) => crate::logging::warn(&format!("ACP account usage: {error:#}")),
            }
        });
    }

    /// `_jcode/account_usage` request: the same snapshot, on demand.
    pub(super) async fn handle_account_usage(&self, message: JsonRpcMessage) -> Result<()> {
        let Some(id) = message.id else {
            return Ok(());
        };
        match fetch_account_usage().await {
            Ok(usage) => self.write_result(id, usage).await,
            Err(error) => {
                self.write_error_value(id, JSONRPC_SERVER_ERROR, format!("{error:#}"))
                    .await
            }
        }
    }

    /// `_jcode/steer`: queue a user message into the running turn of a session.
    pub(super) async fn handle_steer(&self, message: JsonRpcMessage) -> Result<()> {
        let Some(id) = message.id else {
            return Ok(());
        };
        let parsed = required_session_id(&message.params)
            .and_then(|session| Ok((session, prompt_from_params(&message.params)?)));
        let (session_id, (content, images)) = match parsed {
            Ok(value) => value,
            Err(error) => {
                return self
                    .write_error_value(id, JSONRPC_INVALID_PARAMS, error)
                    .await;
            }
        };
        let Some(session) = self.sessions.lock().await.get(&session_id).cloned() else {
            return self
                .write_error_value(
                    id,
                    JSONRPC_INVALID_PARAMS,
                    format!("Unknown ACP session id: {session_id}"),
                )
                .await;
        };
        let client_id = message.params["clientId"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| crate::id::new_id("steer"));
        let urgent = message.params["urgent"].as_bool().unwrap_or(false);
        let mut state = session.ext.steer.lock().await;
        if !state.open
            || !session.prompt_running.load(Ordering::SeqCst)
            || session.cancel_requested.load(Ordering::SeqCst)
        {
            drop(state);
            return self.write_no_active_turn(id).await;
        }
        let request_id = session.next_id();
        let sent = session
            .send(&Request::SoftInterrupt {
                id: request_id,
                content: content.clone(),
                jarvis_voice: false,
                images: images.clone(),
                urgent,
                client_id: Some(client_id.clone()),
            })
            .await;
        if sent.is_err() {
            drop(state);
            return self.write_no_active_turn(id).await;
        }
        state.pending.push(PendingSteer {
            client_id: client_id.clone(),
            request_id,
            content,
            images,
        });
        drop(state);
        self.write_result(id, json!({"queued": true, "clientId": client_id}))
            .await
    }

    async fn write_no_active_turn(&self, id: Value) -> Result<()> {
        self.write_value(
            json!({"jsonrpc":"2.0","id":id,"error":{"code":JSONRPC_SERVER_ERROR,
            "message":"No running turn to steer; send it with session/prompt",
            "data":{"jcode":{"kind":"no_active_turn"}}}}),
        )
        .await
    }

    async fn write_steer_update(
        &self,
        session: &DaemonSession,
        steer: &PendingSteer,
        status: &str,
        point: Option<&str>,
    ) -> Result<()> {
        let mut params = json!({"sessionId":session.session_id,"clientId":steer.client_id,
            "status":status,"content":steer.content});
        if let Some(point) = point {
            params["point"] = json!(point);
        }
        self.write_ext_notes(vec![(STEER, "_jcode/steer_update", params)])
            .await
    }

    /// A `session/prompt` starts: it owns `prompt_id` and accepts steers.
    pub(super) async fn open_steering(&self, session: &DaemonSession, prompt_id: u64) {
        *session.ext.steer.lock().await = SteerState {
            open: true,
            turns: vec![prompt_id],
            ..SteerState::default()
        };
    }

    /// The prompt resent its message as `new` after the daemon refused `old`.
    pub(super) async fn retry_turn(&self, session: &DaemonSession, old: u64, new: u64) {
        let mut state = session.ext.steer.lock().await;
        state.turns.retain(|turn| *turn != old);
        state.turns.push(new);
    }

    /// Whether `id` is a daemon turn this prompt owns: its own or a steer's follow-up.
    pub(super) async fn owns_turn(&self, session: &DaemonSession, id: u64) -> bool {
        session.ext.steer.lock().await.turns.contains(&id)
    }

    /// Report steers the daemon injected. Called from the shared event path
    /// (`forward_daemon_event`), so a steer that lands after its prompt ended
    /// still gets its one `_jcode/steer_update`.
    pub(super) async fn report_injected_steers(
        &self,
        session: &DaemonSession,
        event: &ServerEvent,
    ) -> Result<()> {
        let ServerEvent::SoftInterruptInjected {
            client_ids, point, ..
        } = event
        else {
            return Ok(());
        };
        let mut state = session.ext.steer.lock().await;
        for client_id in client_ids {
            let Some(index) = state.pending.iter().position(|s| &s.client_id == client_id) else {
                continue;
            };
            let steer = state.pending.remove(index);
            // An idle daemon starts a new turn from a late steer; this prompt owns it.
            if point == "turn_start" && state.open {
                state.turns.push(steer.request_id);
            }
            self.write_steer_update(session, &steer, "injected", Some(point))
                .await?;
        }
        Ok(())
    }

    /// Track steer delivery. Returns true when the prompt may finish: every
    /// owned turn is done and no steer is still undelivered.
    pub(super) async fn observe_steering(
        &self,
        session: &DaemonSession,
        event: &ServerEvent,
    ) -> Result<bool> {
        let mut state = session.ext.steer.lock().await;
        match event {
            ServerEvent::Done { id } => {
                state.turns.retain(|turn| turn != id);
            }
            ServerEvent::SoftInterruptsCancelled { id, cancelled, .. }
                if state.cancel_id == Some(*id) =>
            {
                state.cancel_id = None;
                let undelivered: Vec<PendingSteer> = std::mem::take(&mut state.pending);
                for steer in undelivered {
                    if !cancelled.contains(&steer.client_id) {
                        continue;
                    }
                    if session.cancel_requested.load(Ordering::SeqCst) {
                        self.write_steer_update(session, &steer, "cancelled", None)
                            .await?;
                        continue;
                    }
                    // The turn ended before a safe point: run it as a follow-up turn.
                    let turn = session.next_id();
                    let planning = session.ui_state.lock().await.planning_mode;
                    session
                        .send(&Request::Message {
                            id: turn,
                            jarvis_voice: false,
                            content: steer.content.clone(),
                            images: steer.images.clone(),
                            system_reminder: planning.then(|| PLAN_MODE_REMINDER.to_string()),
                            active_skill: None,
                            no_reply: false,
                        })
                        .await?;
                    state.turns.push(turn);
                    self.write_steer_update(session, &steer, "followup_turn", None)
                        .await?;
                }
            }
            _ => return Ok(false),
        }
        if !state.turns.is_empty() || state.cancel_id.is_some() {
            return Ok(false);
        }
        if state.pending.is_empty() {
            state.open = false;
            return Ok(true);
        }
        // Undelivered steers: the daemon either still queues them or is starting a
        // turn from one. Its cancel reply, ordered after the steers, tells which.
        let cancel = session.next_id();
        session
            .send(&Request::CancelSoftInterrupts {
                id: cancel,
                client_ids: Some(state.pending.iter().map(|s| s.client_id.clone()).collect()),
            })
            .await?;
        state.cancel_id = Some(cancel);
        Ok(false)
    }

    /// The prompt ends early (error or cancel): drop undelivered steers from the
    /// daemon queue so they cannot leak into a later turn, and report them.
    pub(super) async fn close_steering(&self, session: &DaemonSession) -> Result<()> {
        let mut state = session.ext.steer.lock().await;
        state.open = false;
        let pending = std::mem::take(&mut state.pending);
        if pending.is_empty() {
            return Ok(());
        }
        let _ = session
            .send(&Request::CancelSoftInterrupts {
                id: session.next_id(),
                client_ids: Some(pending.iter().map(|s| s.client_id.clone()).collect()),
            })
            .await;
        for steer in &pending {
            self.write_steer_update(session, steer, "cancelled", None)
                .await?;
        }
        Ok(())
    }
}
