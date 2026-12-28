//! Native Persistent reasoning and its client-side fallback for Codex and
//! compacted API conversations.
use super::*;
use jcode_message_types::{ContentBlock, Role};
use serde_json::json;

pub(super) fn supported(model: &str, effort: Option<&str>) -> bool {
    effort == Some("persistent")
        && jcode_provider_core::reasoning::supports_openai_persistent(model)
}

fn client_budget(start: Option<chrono::DateTime<chrono::Utc>>) -> Value {
    budget_until(start.and_then(|ts| ts.checked_add_signed(chrono::Duration::hours(24))))
}

fn budget_until(deadline: Option<chrono::DateTime<chrono::Utc>>) -> Value {
    // Legacy transcripts can lack timestamps. A wall-clock fallback changes
    // the prefix (and extends the budget) on every retry or tool callback.
    let deadline = deadline
        .map(|ts| ts.to_rfc3339())
        .unwrap_or_else(|| "24 hours after the start of this task".to_owned());
    json!({"role":"developer", "content":format!(
        "<persistent_mode>\nKeep working on the requested task until complete. Verify the result and follow through on useful in-scope next steps. Respect user boundaries. The task deadline is {deadline}. Use the clock if available to check time. Finish promptly once done, without waiting out the budget.\n</persistent_mode>"
    )})
}

fn is_context(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with("<system-reminder>")
        || text.starts_with("[System reminder:")
        || jcode_base::todo::is_auto_poke_message(text)
        || jcode_base::message::is_background_task_notification_content(text)
        || is_swarm_delivery(text)
        || (text.starts_with("Agent ")
            && text.split_once("\n\n").is_some_and(|(_, body)| {
                body.starts_with("Lane plan:\n") || body.starts_with("Final response:\n")
            }))
}

// Matches `scope from sender: body` emitted by client_comm_message. A
// Markdown heading such as "# Notes from today: ..." isn't a channel.
fn is_swarm_delivery(text: &str) -> bool {
    let Some((scope, sender)) = text
        .split_once(": ")
        .and_then(|(header, _)| header.split_once(" from "))
    else {
        return false;
    };
    !sender.is_empty()
        && !sender.contains('\n')
        && (matches!(scope, "DM" | "Cross-swarm DM" | "broadcast")
            || (scope.starts_with('#') && scope.len() > 1 && !scope.contains(char::is_whitespace)))
}

fn starts_task(message: &ChatMessage) -> bool {
    !message.content.iter().any(|block| match block {
        ContentBlock::ToolResult { .. } | ContentBlock::OpenAICompaction { .. } => true,
        ContentBlock::Text { text, .. } => {
            // Provider-facing messages lack display roles. Strip only a
            // timestamp that Jcode attached to this particular message.
            let unstamped = message
                .timestamp
                .filter(|_| text.starts_with('['))
                .and_then(|ts| {
                    text.strip_prefix(&format!("[{}] ", ChatMessage::format_timestamp(&ts)))
                });
            is_context(unstamped.unwrap_or(text))
        }
        _ => false,
    })
}

// Match build_responses_input_with_media: each text/media run emits one
// user item. A rejected compaction emits its own user placeholder, which
// must not consume the next real prompt's timestamp.
fn user_item_sources(message: &ChatMessage) -> impl Iterator<Item = &ChatMessage> {
    let mut in_content = false;
    message.content.iter().filter_map(move |block| match block {
        ContentBlock::Text { .. } | ContentBlock::Image { .. } | ContentBlock::Video { .. }
            if !in_content =>
        {
            in_content = true;
            Some(message)
        }
        ContentBlock::ToolResult { .. } => {
            in_content = false;
            None
        }
        ContentBlock::OpenAICompaction { encrypted_content } => {
            in_content = false;
            (!jcode_provider_openai::openai_encrypted_content_is_sendable(encrypted_content))
                .then_some(message)
        }
        _ => None,
    })
}

pub(super) enum BudgetSource {
    Context,
    Prompt(Option<chrono::DateTime<chrono::Utc>>),
}

fn budget_sources(messages: &[ChatMessage]) -> impl Iterator<Item = BudgetSource> {
    messages
        .iter()
        .filter(|m| m.role == Role::User)
        .flat_map(user_item_sources)
        .map(|message| {
            if starts_task(message) {
                BudgetSource::Prompt(message.timestamp)
            } else {
                BudgetSource::Context
            }
        })
}

pub(super) fn insert_client_budgets(input: &mut Vec<Value>, messages: &[ChatMessage]) {
    insert_budgets(input, budget_sources(messages));
}

/// Never move an already-sent developer message to the newest user-role
/// item. That invalidates the WebSocket cursor even on an append-only turn.
fn insert_budgets(input: &mut Vec<Value>, mut sources: impl Iterator<Item = BudgetSource>) {
    let mut out = Vec::with_capacity(input.len() + 1);
    let mut needs_budget = true;
    for item in input.drain(..) {
        if item["type"] == "compaction" {
            needs_budget = true;
        } else if item["role"] == "user"
            && let Some(BudgetSource::Prompt(start)) = sources.next()
        {
            out.push(client_budget(start));
            needs_budget = false;
        } else if needs_budget && item["type"] == "function_call" {
            // A native compaction can hide the prompt but retain a tool
            // round. Keep the original relative budget, never restart it at
            // the timestamp of the next notification or split a call pair.
            out.push(client_budget(None));
            needs_budget = false;
        }
        out.push(item);
    }
    *input = out;
}

/// Turn-local proof that the builder actually selected Persistent. Neither
/// `effort: disabled` nor transcript text is authorization to change effort.
/// Keep only the anchors and local clock, not a second copy of the history.
pub(super) enum Fallback {
    Codex,
    Native {
        sources: Vec<BudgetSource>,
        clock: Option<(usize, Value)>,
        local_clock_calls: Vec<usize>,
        suspended_compaction: Option<Value>,
    },
}

const LOCAL_CLOCK_HISTORY: &str = "jcode_local_clock";

// The hosted clock reserves `clock` even in replayed function_call names.
// A switch from Codex or client-budget Max can bring those calls across,
// including before a compaction. Only change the outgoing history, never
// the callable tool set, call IDs, outputs, or native clock_call items.
fn alias_local_clock_calls(request: &mut Value) -> Vec<usize> {
    let mut changed = Vec::new();
    if let Some(input) = request["input"].as_array_mut() {
        for (index, item) in input.iter_mut().enumerate() {
            if item["type"] == "function_call" && item["name"] == "clock" {
                item["name"] = LOCAL_CLOCK_HISTORY.into();
                changed.push(index);
            }
        }
    }
    changed
}

pub(super) fn finish_request(
    mut request: Value,
    messages: &[ChatMessage],
    api_tools: &[Value],
    requested: Option<&str>,
) -> (Value, Option<Fallback>) {
    if !request["model"]
        .as_str()
        .is_some_and(|model| supported(model, requested))
    {
        return (request, None);
    }
    // Codex and compacted API switches already use a client budget. The
    // latter is already at Max and has nothing further to downgrade.
    let fallback = match request["reasoning"]["effort"].as_str() {
        Some("disabled" | "max") => {
            let codex = request["reasoning"]["effort"] == "disabled";
            if let Some(input) = request["input"].as_array_mut() {
                insert_client_budgets(input, messages);
            }
            codex.then_some(Fallback::Codex)
        }
        _ if enabled(&request) => Some(Fallback::Native {
            // The API treats context_management as abridged tool history even
            // below its threshold. A switch (including stateless replay) adds
            // the clock in input, so only that form must suspend auto-compaction.
            // Fresh Persistent requests put both reasoning and clock up front.
            suspended_compaction: if request.get("reasoning").is_none() {
                request
                    .as_object_mut()
                    .and_then(|r| r.remove("context_management"))
            } else {
                None
            },
            sources: budget_sources(messages).collect(),
            local_clock_calls: alias_local_clock_calls(&mut request),
            clock: api_tools.iter().enumerate().find_map(|(index, tool)| {
                (tool["type"] == "function" && tool["name"] == "clock")
                    .then(|| (index, tool.clone()))
            }),
        }),
        _ => None,
    };
    (request, fallback)
}

/// A compaction starts a new replay window. The first deadline in that
/// window marks where Persistent was activated, not a new tool result.
pub(super) fn configure(input: &mut Vec<Value>, tools: &mut Vec<Value>) -> Option<Value> {
    let start = input
        .iter()
        .rposition(|item| item["type"] == "compaction")
        .map_or(0, |i| i + 1);
    let window = &input[start..];
    let boundary = window
        .iter()
        .position(|item| item["type"] == "reasoning_deadline")
        .unwrap_or(window.len());
    let prior_output = window[..boundary].iter().any(|item| {
        item["role"] == "assistant"
            || matches!(
                item["type"].as_str(),
                Some(
                    "reasoning"
                        | "function_call"
                        | "function_call_output"
                        | "custom_tool_call"
                        | "web_search_call"
                )
            )
    });
    if prior_output && start != 0 {
        // The envelope cannot enable Persistent after output, and adding
        // the clock via configuration_update requires unabridged tool history.
        // Keep the encrypted context and completed calls, not a doomed retry.
        // The caller supplies the same client deadline as on the Codex route.
        strip_timing(input);
        return Some(openai_stream_runtime::reasoning_payload("max"));
    }

    let reasoning = json!({"experimental":{"persistent":{"deadline":"24h"}}});
    let clock = json!({"type":"clock"});
    tools.retain(|tool| tool["type"] != "function" || tool["name"] != "clock");
    if prior_output {
        // With store=false restore the original switch just before its
        // recorded deadline on follow-ups. This branch has no compaction.
        input.insert(
            boundary,
            json!({
                "type":"configuration_update", "reasoning":reasoning,
                "tools":{"add":[{"definition":clock}]}
            }),
        );
        None
    } else {
        tools.push(clock);
        Some(reasoning)
    }
}

fn is_update(item: &Value) -> bool {
    item["type"] == "configuration_update"
        && item.pointer("/reasoning/experimental/persistent").is_some()
}

pub(super) fn enabled(request: &Value) -> bool {
    request
        .pointer("/reasoning/experimental/persistent")
        .is_some()
        || (request.get("reasoning").is_none()
            && request["input"]
                .as_array()
                .is_some_and(|input| input.iter().any(is_update)))
}

impl Fallback {
    /// Only exact validation failures, never a quoted message in another
    /// error, a policy code, or an error carrying additional diagnostics.
    pub(super) fn rejection(&self, body: &str) -> Option<&'static str> {
        const SWITCH: &str =
            "Use a configuration_update to switch to persistent reasoning after the first request.";
        const TOOL_HISTORY: &str = "Tool updates require the full tool history.";
        let body = body.trim();
        let parsed = serde_json::from_str::<Value>(body);
        let message = if let Ok(error) = &parsed {
            let mut fields = error.as_object()?;
            if fields.len() == 1
                && let Some(error) = fields.get("error")
            {
                fields = error.as_object()?;
            }
            let mut message = None;
            for (key, value) in fields {
                match key.as_str() {
                    "message" | "detail" if message.is_none() => message = Some(value.as_str()?),
                    "type" | "code" if value.is_null() || value == "invalid_request_error" => {}
                    // Never treat a generic parameter error as a retry signal.
                    "code"
                        if fields.get("type")?.as_str()? == "invalid_request_error"
                            && matches!(
                                (
                                    value.as_str()?,
                                    fields.get("param")?.as_str()?,
                                    fields.get("message")?.as_str()?
                                ),
                                ("invalid_value", "reasoning.experimental.persistent", SWITCH)
                                    | ("unsupported_value", "input", TOOL_HISTORY)
                            ) => {}
                    "param" if value.is_null() || value.is_string() => {}
                    _ => return None,
                }
            }
            message?
        } else {
            body
        };
        match message {
            SWITCH => Some("OpenAI rejected the Persistent reasoning switch"),
            // The clock configuration_update needs unabridged tool history.
            // Replay at Max with the function clock and client budgets.
            TOOL_HISTORY | "Tool updates require the full tool history"
                if matches!(self, Self::Native { .. }) =>
            {
                Some("OpenAI rejected the clock tool update")
            }
            "Unsupported tool type: clock" if matches!(self, Self::Native { .. }) => {
                Some("OpenAI rejected clock")
            }
            _ => None,
        }
    }

    /// The encrypted context can conceal earlier output. A configuration
    /// update adding the hosted clock also requires unabridged tool history,
    /// so never guess a new activation point on a rejected replay.
    pub(super) fn apply(self, request: &mut Value) {
        request["reasoning"] = openai_stream_runtime::reasoning_payload("max");
        let Self::Native {
            sources,
            clock,
            local_clock_calls,
            suspended_compaction,
        } = self
        else {
            // Codex already has the local tools and exact client budgets.
            return;
        };
        if let Some(compaction) = suspended_compaction {
            request["context_management"] = compaction;
        }
        if let Some(tools) = request["tools"].as_array_mut() {
            tools.retain(|tool| tool["type"] != "clock");
            if let Some((index, clock)) = clock {
                tools.insert(index.min(tools.len()), clock);
            }
        }
        if let Some(input) = request["input"].as_array_mut() {
            // Restore before inserting budgets or stripping timing items. A
            // different tool may already have used the historical alias.
            for index in local_clock_calls {
                if let Some(item) = input.get_mut(index)
                    && item["type"] == "function_call"
                    && item["name"] == LOCAL_CLOCK_HISTORY
                {
                    item["name"] = "clock".into();
                }
            }
            // Keep a recorded activation's absolute deadline in place. When
            // coming from OAuth there need not be any native timing items.
            let mut recorded = false;
            for item in input
                .iter_mut()
                .rev()
                .take_while(|i| i["type"] != "compaction")
            {
                if item["type"] == "reasoning_deadline"
                    && let Some(timestamp) = item["deadline"].as_str()
                    && let Ok(deadline) = timestamp.parse()
                {
                    *item = budget_until(Some(deadline));
                    recorded = true;
                }
            }
            strip_timing(input);
            if !recorded {
                insert_budgets(input, sources.into_iter());
            }
        }
    }
}

fn strip_timing(input: &mut Vec<Value>) {
    input.retain(|item| {
        !is_update(item) && !jcode_message_types::provider_native::is_openai_timing_item(item)
    });
    for item in input {
        if item["role"] == "assistant"
            && let Some(message) = item.as_object_mut()
        {
            message.remove("phase");
        }
    }
}
