//! The gateway's continuation is a model input, not a display transcript.
//! Recover earlier messages for replay only. Never send this view to a model.
use super::*;
use std::ops::Range;

// ExecutionWorker::fork starts a fresh, unbound sess_<uuid-v4>. A session
// name alone is not evidence of an internal request.
fn worker_session(session: &str) -> bool {
    session.strip_prefix("sess_").is_some_and(|id| {
        id.len() == 36
            && id.bytes().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                14 => b == b'4',
                19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
                _ => b.is_ascii_hexdigit(),
            })
    })
}

/// Status and onboarding collapse whitespace. History preserves newlines.
/// All three can clip inside the context. Never reconstruct input from it.
pub(crate) fn is_auxiliary_preview(session: &str, prompt: &str) -> bool {
    if !worker_session(session) {
        return false;
    }
    match prompt.strip_prefix("**User:**") {
        Some(body) if body.starts_with('\n') => context_preview(&body[1..].replace('\n', " ")),
        Some(body) => body.strip_prefix(' ').is_some_and(context_preview),
        None => false,
    }
}

pub(super) fn submitted_prompt(event: &OnboardingEvent) -> &str {
    event
        .detail
        .split_once(" · ")
        .map_or(&event.detail, |(_, text)| text)
}

fn auxiliary_submission(event: &OnboardingEvent) -> bool {
    event.kind == "submitted"
        && event
            .session_id
            .as_deref()
            .is_some_and(|id| is_auxiliary_preview(id, submitted_prompt(event)))
}

fn auxiliary_usage(usage: &SessionUsageSnapshot) -> bool {
    usage
        .last_prompt
        .as_deref()
        .is_some_and(|text| is_auxiliary_preview(&usage.session_id, text))
}

pub(super) fn background_preview(info: &SessionInfo) -> bool {
    info.usage.as_ref().is_some_and(auxiliary_usage)
        || info.onboarding.iter().any(auxiliary_submission)
}

/// A failed background turn frequently has no saved transcript. Keep its
/// subsequent error rows marked, without borrowing a sibling tenant's ID.
pub(crate) fn background_sessions(
    snap: &GatewayStatusSnapshot,
) -> std::collections::BTreeSet<(&str, &str)> {
    let mut background = std::collections::BTreeSet::new();
    for row in &snap.session_usage {
        if auxiliary_usage(row) {
            background.insert((row.tenant_id.as_str(), row.session_id.as_str()));
        }
    }
    for tenant in &snap.onboarding {
        for event in &tenant.events {
            if auxiliary_submission(event)
                && let Some(id) = event.session_id.as_deref()
            {
                background.insert((tenant.tenant_id.as_str(), id));
            }
        }
    }
    background
}

pub(super) fn context_preview(prompt: &str) -> bool {
    prompt
        .strip_prefix("<system-reminder> # Session Context ")
        .is_some_and(|fields| {
            fields
                .strip_prefix("Self-development mode: desktop ")
                .unwrap_or(fields)
                .starts_with("Date: ")
        })
}

pub(super) enum Completed {
    /// Verified prompt through final reply, excluding any subsequent retries.
    Conversation(Vec<Range<usize>>),
    /// Nested replies belong to the captured chat, not the worker's ledger.
    Auxiliary,
}

pub(super) struct History {
    pub messages: Vec<Value>,
    pub completed: Completed,
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

// CompactionManager prepends a single untimed user envelope. Do not classify
// a real prompt by a heading, or expose an opaque native compaction item.
fn checkpoint(message: &Value) -> Option<String> {
    let [block] = array(&message["content"]) else {
        return None;
    };
    if message["role"] != "user" || !message["timestamp"].is_null() {
        return None;
    }
    match block["type"].as_str()? {
        "open_a_i_compaction" => Some("Context compacted".into()),
        "text" => {
            let body = block["text"]
                .as_str()?
                .strip_prefix("## Previous Conversation Summary\n\n")?
                .strip_suffix("\n\n---\n\n")?;
            let dropped = body
                .strip_prefix("**[Emergency compaction]**: ")
                .and_then(|s| s.split_whitespace().next())
                .map(str::parse::<usize>);
            Some(match dropped {
                Some(Ok(n)) => {
                    format!("Emergency compaction · {n} messages removed from model context")
                }
                Some(Err(_)) | None => "Context compacted".into(),
            })
        }
        _ => None,
    }
}

fn text(message: &Value) -> String {
    array(&message["content"])
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

// store_result writes the submitted history, current input and text-only
// answer to the relay baseline. The native tail also has this turn's tools.
// Only splice at an exact shared suffix through the submitted input.
fn relay_prefix<'a>(relay: &'a [Value], tail: &[Value]) -> Option<&'a [Value]> {
    let [.., input, answer] = relay else {
        return None;
    };
    let last = tail.last()?;
    if input["role"] != "user"
        || answer["role"] != "assistant"
        || last["role"] != "assistant"
        || text(last) != text(answer)
    {
        return None;
    }
    let submitted = &relay[..relay.len() - 1];
    // A streamed tool round has different clocks on the gateway and client.
    let same = |a: &Value, b: &Value| a["role"] == b["role"] && a["content"] == b["content"];
    let end = tail.iter().rposition(|m| same(m, input))? + 1;
    let (prefix, shared) = submitted.split_at(submitted.len().checked_sub(end)?);
    shared
        .iter()
        .zip(tail)
        .all(|(a, b)| same(a, b))
        .then_some(prefix)
}

fn message(role: &str, text: &str) -> Value {
    json!({"role": role, "content": [{"type": "text", "text": text}]})
}

// Session::ensure_initial_session_context_message persists this provider-only
// block. A heading, quoted reminder or reminder followed by input isn't it.
fn session_context(text: &str) -> bool {
    let Some(fields) = text
        .strip_prefix("<system-reminder>\n# Session Context\n")
        .and_then(|s| s.strip_suffix("\n</system-reminder>"))
    else {
        return false;
    };
    let fields = fields
        .strip_prefix("Self-development mode: desktop\n")
        .unwrap_or(fields);
    (fields.starts_with("Date: ") || fields.starts_with("OS: "))
        && !fields.contains("<system-reminder>")
        && !fields.contains("</system-reminder>")
}

// The legacy memory sidecar sent Agent::build_transcript_for_extraction as
// one prompt on a fresh worker. Only its complete leading context verifies
// the delimiters. Never deserialize commands, tools or results from its text.
fn extraction_messages(messages: &[Value]) -> Option<Vec<Value>> {
    let request = match messages {
        [request] => request,
        [request, reply]
            if reply["role"] == "assistant"
                && array(&reply["content"])
                    .iter()
                    .all(|block| block["type"] == "text") =>
        {
            request
        }
        _ => return None,
    };
    let [block] = array(&request["content"]) else {
        return None;
    };
    if request["role"] != "user" || block["type"] != "text" {
        return None;
    }
    let raw = block["text"].as_str()?.strip_prefix("**User:**\n")?;
    let raw = raw.strip_suffix("\n\n").unwrap_or(raw);
    let Some((context, body)) = raw.split_once("\n\n**User:**\n") else {
        return session_context(raw).then(Vec::new);
    };
    if !session_context(context) {
        return None;
    }
    let mut recovered = captured_rows(body);
    if let (Some(first), Some(time)) = (recovered.first_mut(), request.get("timestamp")) {
        first["timestamp"] = time.clone();
    }
    Some(recovered)
}

fn captured_rows(body: &str) -> Vec<Value> {
    const MAX_ROWS: usize = 16_384;
    let mut rows = vec![];
    let mut after_tool = false;
    let mut push = |role: &str, text: &str| {
        if role == "user" && after_tool && text.starts_with("[Result: ") && text.ends_with(']') {
            rows.push(json!({"role":"system", "content":text}));
        } else if !text.is_empty() {
            rows.push(message(role, text));
        }
        after_tool = role == "assistant"
            && text
                .lines()
                .any(|s| s.starts_with("[Used tool: ") && s.ends_with(']'));
        rows.len()
    };
    // Only whole headers after a row separator count. In particular, leave
    // role examples in fenced Markdown inside the user's original text.
    let (mut role, mut start, mut offset) = ("user", 0, 0);
    let mut fence = None;
    for line in body.split_inclusive('\n') {
        let end = offset;
        offset += line.len();
        if let Some(mark) = ["```", "~~~"]
            .into_iter()
            .find(|s| line.trim_start().starts_with(s))
        {
            fence = match fence {
                Some(open) if open == mark => None,
                _ => fence.or(Some(mark)),
            };
        }
        let next = match line {
            "**User:**\n" => "user",
            "**Assistant:**\n" => "assistant",
            _ => continue,
        };
        if fence.is_none() && body[start..end].ends_with("\n\n") {
            let count = push(role, &body[start..end - 2]);
            role = next;
            start = offset;
            // One uploaded text block must not expand to millions of JSON
            // messages. Retain any overflow verbatim in the final row.
            if count + 1 >= MAX_ROWS {
                break;
            }
        }
    }
    push(role, &body[start..]);
    rows
}

fn pairs(turns: &[Value]) -> Vec<Value> {
    turns
        .iter()
        .flat_map(|turn| {
            [("user", "prompt"), ("assistant", "response")]
                .into_iter()
                .filter_map(|(role, key)| turn[key].as_str().map(|s| message(role, s)))
        })
        .collect()
}

pub(super) fn for_replay(saved: &Value, session: &str) -> History {
    let native = array(&saved["context"]["history"]);
    let relay = array(&saved["relay_history"]);
    let turns = array(&saved["turns"]);
    let source = if native.is_empty() { relay } else { native };
    let notice = source.first().and_then(checkpoint);
    let mut messages = if let Some(notice) = &notice {
        let tail = &source[1..];
        let mut messages = Vec::new();
        if !native.is_empty()
            && let Some(prefix) = relay_prefix(relay, tail)
        {
            // The relay itself may already have checkpointed an older prefix.
            let skip = usize::from(prefix.first().and_then(checkpoint).is_some());
            messages.extend_from_slice(&prefix[skip..]);
        }
        messages.push(json!({"role":"system", "content":notice}));
        messages.extend_from_slice(tail);
        messages
    } else if source.is_empty() {
        pairs(turns)
    } else {
        source.to_vec()
    };
    let mut completed = Completed::Conversation(vec![]);
    if worker_session(session)
        && saved["context"]["system"].as_str().is_none_or(|system| {
            system.is_empty() || system.starts_with("You are a memory extraction assistant.")
        })
        && let Some(recovered) = extraction_messages(&messages)
    {
        messages = recovered;
        completed = Completed::Auxiliary;
    }
    // Keep media, tool results and unrelated text in a mixed message. Do
    // this before assigning completed ranges, not while inserting failures.
    messages.retain_mut(|m| {
        if m["role"] != "user" {
            return true;
        }
        let Some(blocks) = m.get_mut("content").and_then(Value::as_array_mut) else {
            return true;
        };
        let was_empty = blocks.is_empty();
        blocks.retain(|b| b["type"] != "text" || !b["text"].as_str().is_some_and(session_context));
        was_empty || !blocks.is_empty()
    });
    let mut history = History {
        messages,
        completed,
    };
    if notice.is_some() {
        history.restore_turns(turns);
    }
    history
}

impl History {
    fn restore_turns(&mut self, turns: &[Value]) {
        // Align from the newest completed reply. A live input has no reply,
        // and identical retries and automatic wake-ups are distinct turns.
        let replies: Vec<_> = self
            .messages
            .iter()
            .enumerate()
            .filter_map(|(i, m)| {
                (m["role"] == "assistant"
                    && !array(&m["content"]).iter().any(|b| b["type"] == "tool_use"))
                .then_some(i)
            })
            .collect();
        let Some(missing) = turns.len().checked_sub(replies.len()) else {
            return;
        };
        let mut prefix = pairs(&turns[..missing]);
        if prefix.len() != 2 * missing {
            return;
        }
        let mut completed: Vec<_> = (0..prefix.len()).step_by(2).map(|i| i..i + 2).collect();
        let mut start = 0;
        for (&reply, turn) in replies.iter().zip(&turns[missing..]) {
            if text(&self.messages[reply]) != turn["response"] {
                return;
            }
            let Some(prompt) = turn["prompt"].as_str() else {
                return;
            };
            let input = (start..reply).rev().find(|&i| {
                let m = &self.messages[i];
                m["role"] == "user"
                    && !array(&m["content"])
                        .iter()
                        .any(|b| b["type"] == "tool_result")
                    && text(m) == prompt
            });
            let prompt_index = match input {
                Some(i) => prefix.len() + i,
                // The cut can land inside the oldest retained tool round.
                None if start == 0 && self.messages[0]["role"] == "system" => {
                    prefix.push(message("user", prompt));
                    prefix.len() - 1
                }
                None => return,
            };
            start = reply + 1;
            completed.push(prompt_index..prefix.len() + start);
        }
        self.completed = Completed::Conversation(completed);
        if !prefix.is_empty() {
            prefix.append(&mut self.messages);
            self.messages = prefix;
        }
    }
}
