use super::{ToolCall, tool_failure_reason};

/// Keep the child diagnostics separate. Treating the entire batch as one
/// command lets a printed log in one section create a false copy badge, or
/// a later successful shell footer erase an earlier failure.
#[derive(Default)]
pub(crate) struct ToolStatus<'a> {
    pub failure: Option<String>,
    pub counts: Option<BatchCompletionCounts>,
    pub children: Vec<ChildStatus<'a>>,
}

pub(crate) struct ChildStatus<'a> {
    pub name: &'a str,
    pub input: &'a serde_json::Value,
    pub output: Option<&'a str>,
    pub failure: Option<String>,
}

impl<'a> ToolStatus<'a> {
    pub fn new(tool: Option<&'a ToolCall>, content: &'a str) -> Self {
        let Some(batch) = tool.filter(|tc| tc.name == "batch") else {
            return Self {
                failure: tool_failure_reason(tool, content),
                ..Self::default()
            };
        };
        let mut counts = parse_batch_completion_counts(content);
        let outputs = parse_batch_sub_outputs_by_index(content);
        let calls = batch
            .input
            .get("tool_calls")
            .and_then(|v| v.as_array())
            .map_or(&[][..], Vec::as_slice);
        let children: Vec<_> = calls
            .iter()
            .enumerate()
            .map(|(i, input)| {
                let name = input
                    .get("tool")
                    .or_else(|| input.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown");
                let command = input
                    .get("parameters")
                    .unwrap_or(input)
                    .get("command")
                    .and_then(|v| v.as_str());
                let output = outputs.get(&(i + 1)).copied();
                let failure = output.and_then(|raw| {
                    jcode_tui_tool_display::failure_reason_for_call(name, command, raw)
                });
                ChildStatus {
                    name,
                    input,
                    output,
                    failure,
                }
            })
            .collect();
        // The runner counts successful tool invocations, so even a nonzero
        // shell exit can be in the footer's success count. Never subtract
        // failures twice, or discard a failure whose section was clipped.
        if let Some(tally) = &mut counts
            && tally.total() == children.len()
        {
            let diagnosed = children
                .iter()
                .filter(|child| child.failure.is_some())
                .count();
            if diagnosed > tally.failed {
                tally.failed = diagnosed;
                tally.succeeded = children.len() - diagnosed;
            }
        }
        let failure = if counts.is_none() && outputs.is_empty() {
            tool_failure_reason(tool, content)
        } else {
            None
        };
        Self {
            failure,
            counts,
            children,
        }
    }

    pub fn failed(&self) -> bool {
        self.failure.is_some()
            || self.counts.is_some_and(|c| c.failed > 0)
            || self.children.iter().any(|child| child.failure.is_some())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BatchCompletionCounts {
    pub succeeded: usize,
    pub failed: usize,
}

impl BatchCompletionCounts {
    pub(crate) fn total(self) -> usize {
        self.succeeded + self.failed
    }
}

pub(crate) fn batch_section_index(line: &str) -> Option<usize> {
    let rest = batch_header_fragment(line)?.strip_prefix("--- [")?;
    let (index, _) = rest.split_once(']')?;
    index.parse::<usize>().ok()
}

fn batch_header_fragment(line: &str) -> Option<&str> {
    let header_start = line.find("--- [")?;
    let header = &line[header_start..];
    if header.ends_with(" ---") {
        Some(header)
    } else {
        None
    }
}

pub(crate) fn is_batch_footer_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("Completed: ") else {
        return false;
    };
    let Some((successes, rest)) = rest.split_once(" succeeded, ") else {
        return false;
    };
    let Some(failures) = rest.strip_suffix(" failed") else {
        return false;
    };

    !successes.is_empty()
        && !failures.is_empty()
        && successes.chars().all(|ch| ch.is_ascii_digit())
        && failures.chars().all(|ch| ch.is_ascii_digit())
}

pub(crate) fn parse_batch_completion_counts(content: &str) -> Option<BatchCompletionCounts> {
    for line in content.lines().rev() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("Completed: ") else {
            continue;
        };
        let Some((successes, rest)) = rest.split_once(" succeeded, ") else {
            continue;
        };
        let Some(failures) = rest.strip_suffix(" failed") else {
            continue;
        };
        let Ok(succeeded) = successes.parse::<usize>() else {
            continue;
        };
        let Ok(failed) = failures.parse::<usize>() else {
            continue;
        };
        return Some(BatchCompletionCounts { succeeded, failed });
    }
    None
}

fn finalize_batch_section(raw: &str) -> &str {
    let content = raw.trim_end_matches(['\n', '\r']);
    if let Some((body, footer)) = content.rsplit_once("\n\n")
        && is_batch_footer_line(footer.trim())
    {
        return body.trim_end_matches(['\n', '\r']);
    }
    if is_batch_footer_line(content.trim()) {
        ""
    } else {
        content
    }
}

#[cfg(test)]
pub(crate) fn parse_batch_sub_outputs(content: &str) -> Vec<&str> {
    parse_batch_sub_outputs_by_index(content)
        .into_values()
        .collect()
}

/// Split only. ToolStatus classifies each borrowed section with the
/// corresponding call, since a command's arguments can explain its status.
pub(crate) fn parse_batch_sub_outputs_by_index(
    content: &str,
) -> std::collections::BTreeMap<usize, &str> {
    let mut results = std::collections::BTreeMap::new();
    let mut current_index: Option<usize> = None;
    let mut current_content_start: Option<usize> = None;
    let mut current_pos = 0usize;

    while current_pos < content.len() {
        let line_start = current_pos;
        let rest = &content[current_pos..];
        let (line, next_pos) = if let Some(rel_end) = rest.find('\n') {
            let end = current_pos + rel_end + 1;
            (&content[current_pos..end], end)
        } else {
            (&content[current_pos..], content.len())
        };
        current_pos = next_pos;
        let trimmed = line.trim_end_matches(['\n', '\r']);

        if let Some(index) = batch_section_index(trimmed) {
            if let (Some(prev_index), Some(start)) = (current_index, current_content_start) {
                results.insert(
                    prev_index,
                    finalize_batch_section(&content[start..line_start]),
                );
            }
            current_index = Some(index);
            current_content_start = Some(current_pos);
        }
    }

    if let (Some(index), Some(start)) = (current_index, current_content_start) {
        results.insert(index, finalize_batch_section(&content[start..]));
    }

    results
}

/// Normalize a batch sub-call object to the effective parameters payload.
/// Supports both canonical shape ({"tool": "...", "parameters": {...}})
/// and recovered flat shape ({"tool": "...", "file_path": "...", ...}).
pub(crate) fn batch_subcall_params(call: &serde_json::Value) -> serde_json::Value {
    if let Some(params) = call.get("parameters") {
        return params.clone();
    }

    if let Some(obj) = call.as_object() {
        let mut flat = serde_json::Map::new();
        for (k, v) in obj {
            if k != "tool" && k != "name" && k != "intent" {
                flat.insert(k.clone(), v.clone());
            }
        }
        return serde_json::Value::Object(flat);
    }

    serde_json::Value::Object(serde_json::Map::new())
}

/// Recover a batch sub-call's model-provided intent from either supported
/// shape: beside `tool`, or inside the canonical `parameters` payload.
pub(crate) fn batch_subcall_intent(
    call: &serde_json::Value,
    params: &serde_json::Value,
) -> Option<String> {
    call.get("intent")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|intent| !intent.is_empty())
        .map(ToString::to_string)
        .or_else(|| crate::message::ToolCall::intent_from_input(params))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_first_batch_section_with_tool_timing_prefix() {
        let content = "[tool timing: start=2026-05-14T14:10:08.525Z finish=2026-05-14T14:10:08.598Z duration=73ms] --- [1] bash ---\nfirst output\n\n--- [2] bash ---\nsecond output\n\nCompleted: 2 succeeded, 0 failed";

        let parsed = parse_batch_sub_outputs_by_index(content);

        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed.get(&1).copied(), Some("first output"));
        assert_eq!(parsed.get(&2).copied(), Some("second output"));
    }

    #[test]
    fn rejects_non_header_lines_containing_batch_marker() {
        assert_eq!(
            batch_section_index("output mentions --- [1] bash --- inline"),
            None
        );
    }
}
