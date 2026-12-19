//! The transcript carries inputs and completed replies. Failures are separate
//! admin diagnostics, never assistant messages or executable shell commands.
use super::*;
use chrono::{DateTime, Duration, Utc};
use std::ops::Range;
use unicode_width::UnicodeWidthStr;

#[cfg(test)]
mod tests;

struct Failure {
    at: u64,
    detail: String,
    prompt: Option<String>,
}

// A gap is the space before a completed turn, or after the final reply. Each
// can contain any number of failed inputs, even identical consecutive retries.
#[derive(Default)]
struct Gap {
    inputs: Vec<usize>,
    end: usize,
    failures: Vec<Failure>,
}

fn input(message: &Value) -> Option<String> {
    if message["role"] != "user" || system_notice(message).is_some() {
        return None;
    }
    let blocks = message["content"].as_array()?;
    if blocks.iter().any(|b| b["type"] == "tool_result") {
        return None;
    }
    let text = blocks
        .iter()
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    (!text.is_empty()).then_some(text)
}

fn gaps(history: &[Value], completed: &[Range<usize>], live: bool) -> Vec<Gap> {
    let mut gaps = vec![];
    let mut gap = Gap::default();
    let mut turns = completed.iter().peekable();
    for (index, message) in history.iter().enumerate() {
        // A reminder can own a whole successful turn, and a single turn can
        // have many tool rounds. Count the saved boundary once, even when
        // its initiating message won't be rendered as a numbered prompt.
        if let Some(turn) = turns.peek()
            && turn.contains(&index)
        {
            if index == turn.start {
                gap.end = index;
                gaps.push(std::mem::take(&mut gap));
            }
            if index + 1 == turn.end {
                turns.next();
            }
            continue;
        }
        if input(message).is_some() {
            gap.inputs.push(index);
        } else if completed.is_empty()
            && message["role"] == "assistant"
            && let Some(answered) = gap.inputs.pop()
        {
            gap.end = answered;
            gaps.push(std::mem::take(&mut gap));
        }
    }
    // A currently streaming prompt has no outcome yet.
    gap.end = if live { gap.inputs.pop() } else { None }.unwrap_or(history.len());
    gaps.push(gap);
    gaps
}

fn matches_error(f: &Failure, at: u64, detail: &str) -> bool {
    fn code(detail: &str) -> Option<u16> {
        let Ok(code) = detail.get(..3)?.parse() else {
            return None;
        };
        Some(code)
    }
    f.at.abs_diff(at) <= 1 && code(&f.detail) == code(detail)
}

fn visible_preview(session: &str, text: &str) -> Option<String> {
    (!text.is_empty() && !is_auxiliary_preview(session, text) && !history::context_preview(text))
        .then(|| text.to_owned())
}

fn collect(gaps: &mut [Gap], turns: &[TurnLogEntry], info: &SessionInfo, live: bool) {
    let last = gaps.len() - 1;
    let success = |t: &TurnLogEntry| t.status.starts_with('2') && t.error.is_none();
    // Old sessions can predate the ledger. Count from the most recent reply.
    let mut completed = last.saturating_sub(turns.iter().filter(|t| success(t)).count());
    for turn in turns {
        if success(turn) {
            completed = (completed + 1).min(last);
            continue;
        }
        let mut detail = turn.status.clone();
        if !turn.provider.is_empty() {
            detail.push_str(&format!(" · {}", turn.provider));
        }
        if let Some(model) = turn.requested_model.as_deref().filter(|model| {
            !model.is_empty() && model.len() <= 128 && !model.chars().any(char::is_control)
        }) {
            detail.push_str(&format!(" · requested {model}"));
        }
        if let Some(reason) = &turn.error {
            detail.push('\n');
            detail.push_str(
                reason
                    .strip_prefix("turn execution or persistence failed: ")
                    .unwrap_or(reason),
            );
        }
        gaps[completed].failures.push(Failure {
            at: turn.at_unix_s,
            detail,
            prompt: None,
        });
    }
    // Onboarding stops at the first reply. Use its submission previews to
    // restore inputs missing from the checkpoint, not to replace full text.
    let first = &mut gaps[0].failures;
    let mut prompt = None;
    let mut cursor = 0;
    for event in &info.onboarding {
        match event.kind.as_str() {
            "submitted" => {
                let text = event
                    .detail
                    .split_once(" · ")
                    .map_or(event.detail.as_str(), |(_, text)| text);
                prompt = event
                    .session_id
                    .as_deref()
                    .and_then(|session| visible_preview(session, text));
            }
            "completed" => break,
            "failed" | "rejected" | "no_reply" if event.kind != "no_reply" || !live => {
                if let Some(offset) = first[cursor..]
                    .iter()
                    .position(|f| matches_error(f, event.at_unix_s, &event.detail))
                {
                    cursor += offset;
                    first[cursor].prompt = prompt.take();
                } else {
                    first.insert(
                        cursor,
                        Failure {
                            at: event.at_unix_s,
                            detail: event.detail.clone(),
                            prompt: prompt.take(),
                        },
                    );
                }
                cursor += 1;
            }
            _ => {}
        }
    }
    let Some(usage) = &info.usage else { return };
    // Status retains just one error, including across later successes. It is
    // not evidence that the last successful prompt was the failing command.
    if let Some(error) = &usage.last_error
        && !gaps
            .iter()
            .flat_map(|g| &g.failures)
            .any(|f| matches_error(f, error.at_unix_s, &error.message))
    {
        let newer = turns
            .iter()
            .filter(|t| success(t) && t.at_unix_s > error.at_unix_s)
            .count();
        let group = &mut gaps[last.saturating_sub(newer)];
        let pos = group.failures.partition_point(|f| f.at <= error.at_unix_s);
        group.failures.insert(
            pos,
            Failure {
                at: error.at_unix_s,
                detail: error.message.clone(),
                prompt: None,
            },
        );
    }
    if !live
        && let Some(failure) = gaps[last].failures.last_mut()
        && failure.prompt.is_none()
        && (last == 0
            || turns
                .last()
                .is_some_and(|t| !success(t) && t.at_unix_s == failure.at))
    {
        failure.prompt = usage
            .last_prompt
            .as_deref()
            .and_then(|text| visible_preview(&usage.session_id, text));
    }
}

/// Error rows are rendered literally by the TUI. Keep the reset time and
/// recovery instructions visible on a normal terminal, not past its edge.
fn diagnostic(f: &Failure, width: usize) -> String {
    let mut out = String::new();
    if let Some(time) = instant(f.at) {
        out.push_str(&format!("{} UTC · ", time.format("%H:%M:%S")));
    }
    for (i, line) in jcode_provider_metadata::redact_key_tokens(&f.detail)
        .lines()
        .enumerate()
    {
        if i != 0 {
            out.push('\n');
        }
        let mut col = if i == 0 { out.width() } else { 0 };
        for (j, word) in line.split_whitespace().enumerate() {
            if col != 0 && col + 1 + word.width() > width {
                out.push('\n');
                col = 0;
            } else if j != 0 {
                out.push(' ');
                col += 1;
            }
            out.push_str(word);
            col += word.width();
        }
    }
    out
}

pub(super) fn instant(at: u64) -> Option<DateTime<Utc>> {
    let Ok(seconds) = i64::try_from(at) else {
        return None;
    };
    DateTime::from_timestamp(seconds, 0)
}

pub(super) fn stamp(m: &Value) -> Option<DateTime<Utc>> {
    let Ok(time) = m["timestamp"].as_str()?.parse() else {
        return None;
    };
    Some(time)
}

// Machine context, background wakes and model checkpoints were never typed.
// Only unwrap a standalone notice, not a reminder followed by actual input.
fn system_notice(message: &Value) -> Option<&str> {
    if message["role"] == "system" {
        return message["content"].as_str();
    }
    let [block] = message["content"].as_array()?.as_slice() else {
        return None;
    };
    if message["role"] != "user" || block["type"] != "text" {
        return None;
    }
    let body = block["text"]
        .as_str()?
        .strip_prefix("<system-reminder>")?
        .strip_suffix("</system-reminder>")?
        .trim();
    (!body.is_empty()
        && !body.contains("<system-reminder>")
        && !body.contains("</system-reminder>"))
    .then_some(body)
}

/// `export_timeline` paces untimed text and tool rounds before sorting display
/// events by timestamp. Reserve room for that playback, independently of the
/// client clock. The actual gateway time is printed on the diagnostic itself.
fn playback_budget(message: &Value) -> Duration {
    let mut ms = 1000;
    for block in message["content"].as_array().into_iter().flatten() {
        ms += 300;
        if block["type"] == "text" && message["role"] == "assistant" {
            ms += 4 * block["text"].as_str().map_or(0, str::len) as i64;
        }
    }
    Duration::milliseconds(ms)
}

pub(super) fn merge(
    history: &mut Vec<Value>,
    completed: &history::Completed,
    turns: &[TurnLogEntry],
    info: &SessionInfo,
    live: bool,
    opened_at: DateTime<Utc>,
) -> Vec<Value> {
    let mut gaps = match completed {
        history::Completed::Conversation(ranges) => gaps(history, ranges, live),
        history::Completed::Auxiliary => vec![Gap {
            end: history.len(),
            ..Gap::default()
        }],
    };
    collect(&mut gaps, turns, info, live);
    // Match from the end: a checkpoint may retain only the last of N retries.
    let mut insertions = vec![];
    for gap in gaps.into_iter().rev() {
        let mut before = gap.end;
        let mut inputs = gap.inputs.into_iter().rev().peekable();
        for mut f in gap.failures.into_iter().rev() {
            if matches!(completed, history::Completed::Auxiliary) {
                // Its gateway preview is the envelope, not another command.
                f.prompt = None;
            }
            if let Some(&index) = inputs.peek()
                && f.prompt.as_ref().is_none_or(|preview| {
                    let Some(text) = input(&history[index]) else {
                        return false;
                    };
                    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    flat.starts_with(preview.trim_end_matches('…'))
                        || preview.contains("<redacted>")
                        || preview.contains("[redacted]")
                })
            {
                inputs.next();
                f.prompt = None;
                insertions.push((index + 1, f));
                before = index;
            } else {
                insertions.push((before, f));
            }
        }
    }
    if insertions.is_empty() && !history.iter().any(|m| system_notice(m).is_some()) {
        return vec![];
    }
    let mut clock = history
        .iter()
        .find_map(stamp)
        .or_else(|| insertions.last().and_then(|(_, first)| instant(first.at)))
        .unwrap_or(opened_at);
    let width = crossterm::terminal::size()
        .map_or(90, |(w, _)| usize::from(w).saturating_sub(8).clamp(20, 90));
    let mut events = vec![];
    let mut messages = std::mem::take(history).into_iter();
    let mut inserted = false;
    for i in 0..=messages.len() {
        while let Some((_, failure)) = insertions.pop_if(|(index, _)| *index == i) {
            if let Some(prompt) = &failure.prompt {
                history.push(json!({"role":"user", "content":[{"type":"text", "text":prompt}], "timestamp":clock}));
                clock += Duration::seconds(1);
            }
            events.push(
                json!({"event":"display_message", "role":"error", "timestamp":clock,
                "content":diagnostic(&failure, width)}),
            );
            clock += Duration::milliseconds(1);
            inserted = true;
        }
        if let Some(mut message) = messages.next() {
            clock = clock.max(stamp(&message).unwrap_or(clock));
            if let Some(body) = system_notice(&message) {
                events.push(json!({"event":"display_message", "role":"system", "timestamp":clock, "content":body}));
                clock += Duration::milliseconds(1);
                inserted = true;
                continue;
            }
            if inserted || history.is_empty() {
                message["timestamp"] = json!(clock);
            }
            inserted = false;
            clock += playback_budget(&message);
            history.push(message);
        }
    }
    events
}
