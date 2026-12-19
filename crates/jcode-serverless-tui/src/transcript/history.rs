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

/// Both admin previews collapse whitespace and clip inside the initial
/// context. Recognize the prefix, but never reconstruct input from it.
pub(crate) fn is_auxiliary_preview(session: &str, prompt: &str) -> bool {
    worker_session(session)
        && prompt
            .strip_prefix("**User:** <system-reminder> # Session Context ")
            .is_some_and(|fields| {
                fields
                    .strip_prefix("Self-development mode: desktop ")
                    .unwrap_or(fields)
                    .starts_with("Date: ")
            })
}

pub(super) struct History {
    pub messages: Vec<Value>,
    /// Verified prompt through final reply, excluding any subsequent retries.
    pub completed: Vec<Range<usize>>,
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

pub(super) fn for_replay(saved: &Value, _session: &str) -> History {
    let native = array(&saved["context"]["history"]);
    let relay = array(&saved["relay_history"]);
    let turns = array(&saved["turns"]);
    let source = if native.is_empty() { relay } else { native };
    let Some(notice) = source.first().and_then(checkpoint) else {
        return History {
            messages: if source.is_empty() {
                pairs(turns)
            } else {
                source.to_vec()
            },
            completed: vec![],
        };
    };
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
    let mut history = History {
        messages,
        completed: vec![],
    };
    history.restore_turns(turns);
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
        self.completed = completed;
        if !prefix.is_empty() {
            prefix.append(&mut self.messages);
            self.messages = prefix;
        }
    }
}
