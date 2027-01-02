//! Opt-in `codemode` tool: run model-written JavaScript in an embedded QuickJS
//! sandbox that can call any tool available to the session.
//!
//! Enabled with `[tools] codemode = true` (or `JCODE_CODEMODE=1`). See
//! `jcode-codemode` for the sandbox itself. This module is the harness side:
//! it lists the session's tools, routes calls through [`Registry::execute`]
//! (so session policy, hooks, and MCP routing all apply), and persists the
//! script `store()` per session between runs.

use super::{Registry, Tool, ToolContext, ToolOutput, WeakRegistry};
use anyhow::Result;
use async_trait::async_trait;
use futures::future::BoxFuture;
use jcode_codemode::{Host, Limits, ToolInfo};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

/// Tools never reachable from inside a script: itself (no recursion) and
/// `batch` (pointless inside a script that already has `Promise.all`).
const EXCLUDED: &[&str] = &["codemode", "batch"];

/// Maximum characters of the final report returned to the model.
const MAX_REPORT_CHARS: usize = 60_000;

// Leave time for the final status read, post-tool feedback and JS settlement.
const WAIT_SETTLEMENT_MARGIN: Duration = Duration::from_secs(15);

tokio::task_local! {
    static WAIT_DEADLINE: Instant;
    static SCRIPT_CALL: (Arc<Mutex<Dispatch>>, usize);
}

/// Apply the shared script budget at the actual built-in wait, after hooks,
/// action inference and defaults. Outside a script the tool's own limit wins.
pub(super) fn cap_wait_seconds(seconds: u64) -> u64 {
    WAIT_DEADLINE
        .try_with(|deadline| {
            seconds.min(deadline.saturating_duration_since(Instant::now()).as_secs())
        })
        .unwrap_or(seconds)
}

pub(super) const BASH_NOT_RUN: &str = "Bash command was not started: its foreground timeout and receipt do not fit the remaining codemode budget. Run the command separately or use run_in_background: true and check it with bg.";

/// A wait can be shortened, but shortening Bash can move work into the
/// worker's own background manager. Refuse before launch instead.
pub(super) fn bash_start_deadline(required: Duration) -> Result<Option<Instant>> {
    let Ok(deadline) = WAIT_DEADLINE.try_with(|deadline| *deadline) else {
        return Ok(None);
    };
    let latest = deadline
        .checked_sub(required)
        .filter(|latest| *latest > Instant::now())
        .ok_or_else(|| anyhow::anyhow!(BASH_NOT_RUN))?;
    Ok(Some(latest))
}

const DESCRIPTION: &str = "Run sandboxed JavaScript to chain, filter, or parallelize tool calls, including MCP. Supply an async function body using await/return; only returned values and console.log reach the conversation.\n\
For large or repeated searches, filter tools.agentgrep results here and return only relevant paths, line numbers, and matching lines.\n\
tools.<name>(args) or callTool(name, args) takes normal tool arguments; JSON output becomes objects, and failures throw. Use Promise.all for independent calls.\n\
listTools(filter?) and describeTool(name) give names and schemas. store(key, value), load(key), storedKeys() persist JSON for the session.\n\
No direct filesystem, network, timers, or modules. Limits: 64 MB heap, 300 s, 2000 tool calls. bg/env waits are capped.";

pub struct CodemodeTool {
    registry: WeakRegistry,
}

impl CodemodeTool {
    pub(super) fn new(registry: WeakRegistry) -> Self {
        Self { registry }
    }
}

#[derive(Deserialize)]
struct CodemodeInput {
    #[serde(alias = "script", alias = "source", alias = "js")]
    code: String,
}

struct RegistryHost {
    registry: Registry,
    ctx: ToolContext,
    dispatch: Arc<Mutex<Dispatch>>,
    wait_deadline: Instant,
    outer_handoff: Option<super::handoff::OuterOwner>,
}

#[derive(Default)]
struct Dispatch {
    started: usize,
    completed: usize,
    stopped: bool,
    pending_bash: BTreeMap<usize, String>,
    on_loss: Option<super::ReceiptReporter>,
}

/// A gateway admission is not the command's exit. Close new dispatches
/// before JS can handle the rejection. Already started siblings still drain.
pub(super) fn record_bash_handoff(id: &str) {
    let Ok((dispatch, n)) = SCRIPT_CALL.try_with(Clone::clone) else {
        // Outside a script there is no JS dispatch to stop.
        return;
    };
    let mut state = dispatch.lock().unwrap_or_else(|e| e.into_inner());
    state.pending_bash.insert(n, id.to_owned());
}

fn handoff_report(tasks: BTreeMap<usize, String>) -> ToolOutput {
    // Bound the notice independently of script logs. Never truncate a task ID
    // or suggest repeating an effectful script to recover a smaller result.
    const SHOWN: usize = 32;
    let mut text = String::from(
        "Bash is continuing in the background. The script stopped issuing tools. Other subcalls may have run, so do not rerun the script or commands. Use bg action=wait with the original task IDs.\n",
    );
    if tasks.len() > SHOWN {
        text.push_str(&format!(
            "Showing {SHOWN} of {} tasks. Use bg action=list for the rest.\n",
            tasks.len()
        ));
    }
    for (n, id) in tasks.into_iter().take(SHOWN) {
        text.push_str(&format!("Subcall {n} · Task ID: {id}\n"));
    }
    ToolOutput::new(text).with_title("codemode: Bash pending")
}

fn lost_receipt() -> super::remote_exec::UnknownToolOutcome {
    super::remote_exec::UnknownToolOutcome::new(
        "Script lost a tool receipt. Earlier subcalls may have completed. Do not rerun the script.",
    )
}

// A host task panic becomes a catchable JS rejection. Stop subsequent dispatches
// during unwind, before the script can handle that rejection and call again.
struct PendingReceipt<'a> {
    dispatch: &'a Mutex<Dispatch>,
    received: bool,
}

impl Drop for PendingReceipt<'_> {
    fn drop(&mut self) {
        let mut state = self.dispatch.lock().unwrap_or_else(|e| e.into_inner());
        if self.received {
            state.completed += 1;
        } else {
            state.stopped = true;
            if let Some(report) = state.on_loss.take() {
                drop(state);
                report(&lost_receipt().into());
            }
        }
    }
}

impl Host for RegistryHost {
    fn call_tool(&self, name: String, args: Value) -> BoxFuture<'static, Result<Value, String>> {
        let registry = self.registry.clone();
        let outer_handoff = self.outer_handoff.clone();
        let ctx = self.ctx.clone();
        let dispatch = self.dispatch.clone();
        let wait_deadline = self.wait_deadline;
        Box::pin(async move {
            let args = match args {
                Value::Object(map) => Value::Object(map),
                other => return Err(format!("arguments must be an object, got {other}")),
            };
            super::env::check_subcall(&ctx.session_id, &name, &args)
                .map_err(|error| error.to_string())?;
            let n = {
                let mut state = dispatch.lock().unwrap_or_else(|e| e.into_inner());
                if state.stopped {
                    return Err("Script stopped after losing a tool receipt".into());
                }
                if !state.pending_bash.is_empty() {
                    return Err("Script stopped while a Bash result is pending".into());
                }
                state.started += 1;
                state.started
            };
            let mut receipt = PendingReceipt {
                dispatch: &dispatch,
                received: false,
            };
            let sub_ctx = ctx.for_subcall(format!("codemode-{n}-{name}"));
            let work = WAIT_DEADLINE.scope(wait_deadline, registry.execute(&name, args, sub_ctx));
            let call = SCRIPT_CALL.scope((dispatch.clone(), n), work);
            let result = if let Some(owner) = outer_handoff {
                super::handoff::scope_with_owner(owner, call).await
            } else {
                call.await
            };
            let promoted = dispatch
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pending_bash
                .contains_key(&n);
            let reply = match result {
                Ok(_) if promoted => Err("Bash result pending. Do not rerun the command.".into()),
                Ok(output) => Ok(jcode_codemode::decode_tool_output(&output.output)),
                Err(err) if err.is::<super::remote_exec::UnknownToolOutcome>() => {
                    drop(receipt);
                    return Err(crate::util::format_error_chain(&err));
                }
                Err(err) => Err(crate::util::format_error_chain(&err)),
            };
            receipt.received = true;
            reply
        })
    }
}

/// Whether the opt-in codemode tool is enabled in config.
pub(crate) fn enabled() -> bool {
    jcode_codemode::AVAILABLE && crate::config::config().tools.codemode
}

fn store_path(session_id: &str) -> Option<PathBuf> {
    let safe: String = session_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if safe.is_empty() {
        return None;
    }
    Some(
        crate::storage::jcode_dir()
            .ok()?
            .join("codemode")
            .join(format!("{safe}.json")),
    )
}

fn load_store(session_id: &str) -> Map<String, Value> {
    store_path(session_id)
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<Map<String, Value>>(&text).ok())
        .unwrap_or_default()
}

fn save_store(session_id: &str, store: &Map<String, Value>) {
    let Some(path) = store_path(session_id) else {
        return;
    };
    if store.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, Value::Object(store.clone()).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn truncate(text: String, max: usize) -> String {
    if text.chars().count() <= max {
        return text;
    }
    let cut: String = text.chars().take(max).collect();
    format!("{cut}\n...(truncated; return a smaller value or store() the rest)")
}

pub(crate) fn render_report(out: &jcode_codemode::RunOutput) -> String {
    let mut report = String::new();
    if !out.logs.is_empty() {
        report.push_str("console:\n");
        for line in &out.logs {
            report.push_str(line);
            report.push('\n');
        }
        if out.logs_truncated {
            report.push_str("...(console output truncated)\n");
        }
        report.push('\n');
    }
    match (&out.error, &out.result) {
        (Some(err), _) => {
            report.push_str("error: ");
            report.push_str(err);
            report.push('\n');
        }
        (None, Some(value)) => {
            report.push_str("result:\n");
            let rendered = match value {
                Value::String(s) => s.clone(),
                other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
            };
            report.push_str(&rendered);
            report.push('\n');
        }
        (None, None) => report.push_str("result: undefined\n"),
    }
    let mut footer = format!(
        "\n[{} tool call{}, {:.1}s",
        out.tool_calls,
        if out.tool_calls == 1 { "" } else { "s" },
        out.elapsed.as_secs_f64()
    );
    if !out.store.is_empty() {
        let keys: Vec<&str> = out.store.keys().map(String::as_str).take(20).collect();
        footer.push_str(&format!(", stored: {}", keys.join(", ")));
    }
    footer.push(']');
    report.push_str(&footer);
    truncate(report, MAX_REPORT_CHARS)
}

#[async_trait]
impl Tool for CodemodeTool {
    fn name(&self) -> &str {
        "codemode"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "required": ["code"],
            "properties": {
                "intent": super::intent_schema_property(),
                "code": {
                    "type": "string",
                    "description": "Body of an async JavaScript function. Use await and return."
                }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let registry = self
            .registry
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("codemode registry is no longer available"))?;
        let params: CodemodeInput = serde_json::from_value(input)?;
        if params.code.trim().is_empty() {
            anyhow::bail!("code is empty");
        }

        let tools: Vec<ToolInfo> = registry
            .definitions_for_session(&ctx.session_id)
            .await
            .into_iter()
            .filter(|def| !EXCLUDED.contains(&def.name.as_str()))
            .map(|def| ToolInfo {
                name: def.name,
                description: def.description,
                input_schema: def.input_schema,
            })
            .collect();

        let store = load_store(&ctx.session_id);
        let limits = Limits {
            timeout: Duration::from_secs(300),
            ..Limits::default()
        };
        let host = Arc::new(RegistryHost {
            registry,
            ctx: ctx.clone(),
            dispatch: Arc::new(Mutex::new(Dispatch {
                on_loss: super::foreground_receipts::current(),
                ..Default::default()
            })),
            wait_deadline: Instant::now() + limits.timeout.saturating_sub(WAIT_SETTLEMENT_MARGIN),
            outer_handoff: super::handoff::current_owner(),
        });
        let out = jcode_codemode::run(params.code, host.clone(), tools, store, limits).await;
        // A catch cannot erase a lost receipt. Even after draining sibling
        // calls, timeouts and task failures can leave outcomes missing. Close
        // admission under the same lock so a late task cannot start afterward.
        let (uncertain, pending) = {
            let mut state = host.dispatch.lock().unwrap_or_else(|e| e.into_inner());
            let uncertain = state.stopped || state.started != state.completed;
            state.stopped = true;
            (uncertain, std::mem::take(&mut state.pending_bash))
        };
        save_store(&ctx.session_id, &out.store);

        crate::logging::info(&format!(
            "[tool:codemode] session={} calls={} elapsed_ms={} error={}",
            ctx.session_id,
            out.tool_calls,
            out.elapsed.as_millis(),
            out.error.as_deref().unwrap_or("none")
        ));

        // JS can catch or filter its result. Deliver task IDs independently
        // without downgrading a genuine receipt loss in another subcall.
        let handoff = (!pending.is_empty()).then(|| handoff_report(pending));
        if uncertain {
            let mut error = lost_receipt();
            if let Some(report) = handoff {
                error = error.with_partial(report);
            }
            return Err(error.into());
        }
        if let Some(report) = handoff {
            return Ok(report);
        }
        let report = render_report(&out);
        if out.error.is_some() && out.tool_calls == 0 && out.logs.is_empty() {
            // Nothing happened: surface as a tool error so the model retries.
            anyhow::bail!("{report}");
        }
        Ok(ToolOutput::new(report).with_title(format!(
            "codemode: {} call{}",
            out.tool_calls,
            if out.tool_calls == 1 { "" } else { "s" }
        )))
    }
}

#[cfg(test)]
#[path = "codemode_tests.rs"]
mod codemode_tests;
