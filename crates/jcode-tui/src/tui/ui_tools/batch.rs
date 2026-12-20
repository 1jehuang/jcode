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
        // Restored history uses "tool" as a placeholder when only the result
        // survived. Recognize a complete envelope there, never in a named
        // read/search result that happens to quote another batch.
        let batch = match tool.map(|tc| tc.name.as_str()) {
            Some("batch" | "functions.batch") => true,
            None | Some("tool") => {
                let receipt = jcode_tui_tool_display::tool_receipt("batch", content);
                receipt.lines().next().and_then(section_header).is_some()
                    && receipt
                        .trim_end()
                        .lines()
                        .next_back()
                        .and_then(BatchCompletionCounts::parse)
                        .is_some()
            }
            _ => false,
        };
        if !batch {
            return Self {
                failure: tool_failure_reason(tool, content),
                ..Self::default()
            };
        };
        let BatchReceipt {
            prefix,
            mut counts,
            mut sections,
        } = parse_batch_receipt(content);
        // A handoff or a rejected batch has no completed children. Never turn
        // the input list alone into green checkmarks.
        let mut failure = tool_failure_reason(tool, prefix);
        if sections.is_empty() && counts.is_none() {
            return Self {
                failure,
                ..Self::default()
            };
        }
        let calls = tool
            .and_then(|tc| tc.input.get("tool_calls"))
            .and_then(|v| v.as_array())
            .map_or(&[][..], Vec::as_slice);
        let mut children = Vec::with_capacity(calls.len().max(sections.len()));
        for (i, input) in calls.iter().enumerate() {
            children.push(ChildStatus::new(input, sections.remove(&(i + 1))));
        }
        // A ToolDone after reconnect can have the receipt but not ToolInput.
        // The section still identifies its tool. Do not allocate by an index
        // copied out of a log, or parse the entire batch as one shell command.
        for section in sections.into_values() {
            children.push(ChildStatus::new(&serde_json::Value::Null, Some(section)));
        }
        // The runner counts successful invocations, including nonzero shell
        // exits. Don't subtract a diagnosed failure twice or erase an omitted one.
        let diagnosed = children.iter().filter(|c| c.failure.is_some()).count();
        if let Some(tally) = &mut counts {
            if diagnosed > tally.failed {
                tally.succeeded = tally.total().saturating_sub(diagnosed);
                tally.failed = diagnosed;
            } else if diagnosed < tally.failed
                && failure.is_none()
                && !(tally.succeeded == 0 && tally.total() == children.len())
            {
                // The footer is authoritative about failure, not about which
                // of several missing sections it came from.
                failure = Some("Batch reported a failure without a diagnostic".into());
            }
        }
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

impl<'a> ChildStatus<'a> {
    pub fn missing_status(&self) -> bool {
        self.output.is_none_or(|raw| {
            jcode_tui_tool_display::canonical_tool_name(self.name) == "bash"
                && raw.trim_end().ends_with("...\n(truncated)")
        })
    }

    fn new(input: &'a serde_json::Value, section: Option<BatchSection<'a>>) -> Self {
        let name = input
            .get("tool")
            .or_else(|| input.get("name"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty() && *s != "?")
            .or_else(|| section.as_ref().map(|s| s.name))
            .unwrap_or("unknown");
        let output = section.map(|s| s.body);
        let params = nested_params(input).unwrap_or(input);
        let failure = output
            .and_then(|raw| jcode_tui_tool_display::failure_reason_for_call(name, params, raw));
        Self {
            name,
            input,
            output,
            failure,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BatchCompletionCounts {
    pub succeeded: usize,
    pub failed: usize,
}

impl BatchCompletionCounts {
    pub(crate) fn total(self) -> usize {
        self.succeeded.saturating_add(self.failed)
    }

    fn parse(line: &str) -> Option<Self> {
        let (ok, failed) = line
            .strip_prefix("Completed: ")?
            .strip_suffix(" failed")?
            .split_once(" succeeded, ")?;
        let (Ok(succeeded), Ok(failed)) = (ok.parse(), failed.parse()) else {
            return None;
        };
        Some(Self { succeeded, failed })
    }
}

struct BatchSection<'a> {
    name: &'a str,
    body: &'a str,
}

struct BatchReceipt<'a> {
    prefix: &'a str,
    counts: Option<BatchCompletionCounts>,
    sections: std::collections::BTreeMap<usize, BatchSection<'a>>,
}

fn section_header(line: &str) -> Option<(usize, &str)> {
    let (index, name) = line
        .strip_prefix("--- [")?
        .strip_suffix(" ---")?
        .split_once("] ")?;
    let Ok(index) = index.parse() else {
        return None;
    };
    (index > 0 && !name.is_empty() && !name.contains(char::is_control)).then_some((index, name))
}

/// Only the final line is a footer. Preserve a leading batch-level diagnostic
/// (e.g. a remote outcome warning) separately from each numbered receipt.
fn parse_batch_receipt(content: &str) -> BatchReceipt<'_> {
    let content =
        jcode_tui_tool_display::tool_receipt("batch", content).trim_end_matches(['\n', '\r']);
    let (body, last) = content.rsplit_once('\n').unwrap_or(("", content));
    let counts = BatchCompletionCounts::parse(last.trim());
    let content = if counts.is_some() { body } else { content };
    let mut sections = std::collections::BTreeMap::new();
    let mut prefix = content;
    let mut current = None;
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let Some((index, name)) = section_header(line.trim_end_matches(['\n', '\r'])) else {
            continue;
        };
        if counts.is_some_and(|counts| index > counts.total())
            || current.is_some_and(|(previous, _, _)| index <= previous)
        {
            continue;
        }
        if let Some((previous, tool, from)) = current {
            let body = content[from..start].trim_end_matches(['\n', '\r']);
            sections.insert(previous, BatchSection { name: tool, body });
        } else {
            prefix = content[..start].trim_end();
        }
        current = Some((index, name, offset));
    }
    if let Some((index, name, from)) = current {
        let body = content[from..].trim_end_matches(['\n', '\r']);
        sections.insert(index, BatchSection { name, body });
    }
    BatchReceipt {
        prefix,
        counts,
        sections,
    }
}

#[cfg(test)]
pub(crate) fn parse_batch_sub_outputs(content: &str) -> Vec<&str> {
    parse_batch_receipt(content)
        .sections
        .into_values()
        .map(|s| s.body)
        .collect()
}

fn nested_params(call: &serde_json::Value) -> Option<&serde_json::Value> {
    ["parameters", "arguments", "args", "input"]
        .into_iter()
        .find_map(|key| call.get(key))
}

/// Normalize a batch sub-call object to the effective parameters payload.
/// Supports both canonical shape ({"tool": "...", "parameters": {...}})
/// and recovered flat shape ({"tool": "...", "file_path": "...", ...}).
pub(crate) fn batch_subcall_params(call: &serde_json::Value) -> serde_json::Value {
    if let Some(params) = nested_params(call) {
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

fn batch_subcall_index(id: &str) -> Option<usize> {
    let index = id.strip_prefix("batch-")?.split('-').next()?;
    match index.parse::<usize>() {
        Ok(index) => Some(index),
        Err(error) => {
            crate::logging::debug(&format!("Invalid batch subcall index: {error}"));
            None
        }
    }
}

pub(in super::super) fn summarize_batch_running_tools_compact(
    running: &[ToolCall],
) -> Option<String> {
    if running.is_empty() {
        return None;
    }

    let mut running_sorted = running.to_vec();
    running_sorted.sort_by(|a, b| {
        batch_subcall_index(&a.id)
            .unwrap_or(usize::MAX)
            .cmp(&batch_subcall_index(&b.id).unwrap_or(usize::MAX))
            .then_with(|| a.id.cmp(&b.id))
    });

    let first = &running_sorted[0];
    let label = match batch_subcall_index(&first.id) {
        Some(idx) => format!("#{} {}", idx, first.name),
        None => first.name.clone(),
    };

    if running_sorted.len() == 1 {
        Some(label)
    } else {
        Some(format!("{} +{}", label, running_sorted.len() - 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_first_batch_section_with_tool_timing_prefix() {
        let content = "[tool timing: start=2026-05-14T14:10:08.525Z finish=2026-05-14T14:10:08.598Z duration=73ms] --- [1] bash ---\nfirst output\n\n--- [2] bash ---\nsecond output\n\nCompleted: 2 succeeded, 0 failed";

        let parsed = parse_batch_sub_outputs(content);

        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed, ["first output", "second output"]);
    }

    #[test]
    fn repeated_headers_and_an_embedded_footer_are_data() {
        let raw = "[batch] --- [1] read ---\n--- [1] bash ---\n--- [42] bash ---\n\nCompleted: 0 succeeded, 1 failed\n\n--- [2] bash ---\nok\n\nCompleted: 2 succeeded, 0 failed";
        let sections = parse_batch_sub_outputs(raw);
        assert_eq!(sections.len(), 2);
        assert!(sections[0].contains("--- [42] bash ---"));
        assert!(sections[0].ends_with("Completed: 0 succeeded, 1 failed"));
        assert_eq!(sections[1], "ok");
    }

    #[test]
    fn argument_aliases_keep_quiet_exit_hints_after_compaction() {
        for key in ["parameters", "arguments", "args", "input"] {
            let input =
                serde_json::json!({"name": "functions.shell_exec", (key): {"command": "rg clue"}});
            let child = ChildStatus::new(
                &input,
                Some(BatchSection {
                    name: "bash",
                    body: "Exit code: 1",
                }),
            );
            assert_eq!(child.failure.as_deref(), Some("no matches · exit 1"));
            assert_eq!(batch_subcall_params(&input)["command"], "rg clue");
        }
    }

    #[test]
    fn rejects_non_header_lines_containing_batch_marker() {
        assert_eq!(section_header("output mentions --- [1] bash ---"), None);
    }
}
