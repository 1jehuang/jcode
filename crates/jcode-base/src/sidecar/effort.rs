use serde::Serialize;

const CLAUDE_MIN_THINKING_BUDGET: u32 = 1_024;
pub(super) const CLAUDE_THINKING_ANSWER_HEADROOM: u32 = 2_048;

/// Reasoning thinking control for the Claude sidecar path, derived from
/// `agents.memory_effort` and the model's capability set (single source of
/// truth: `jcode_provider_core::anthropic_reasoning_caps`).
#[derive(Serialize, Debug)]
#[serde(rename_all = "snake_case", tag = "type")]
pub(super) enum ClaudeThinking {
    Enabled {
        budget_tokens: u32,
    },
    Adaptive {
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<&'static str>,
    },
}

/// Effort control for models that accept `output_config: {effort}`.
#[derive(Serialize)]
pub(super) struct ClaudeOutputConfig {
    pub effort: String,
}

/// Reasoning request parts for the Claude sidecar path, derived from
/// `agents.memory_effort` and the model's capability set (single source of
/// truth: `jcode_provider_core::anthropic_reasoning_caps`).
///
/// Mirrors the runtime's `build_reasoning_request_parts_with_effort`:
/// - `output_config` effort when the model supports it,
/// - a manual thinking budget for manual-thinking models,
/// - adaptive thinking for adaptive-capable models (Sonnet 4.6 style: the
///   request must carry `thinking` for the configured effort to take
///   effect),
/// - nothing when the model has no reasoning control or the effort is `none`.
///
/// Claude requires `thinking.budget_tokens` to be strictly smaller than
/// `max_tokens`. When the configured response limit would clamp the effort's
/// budget, the budget wins and the request limit is raised so memory
/// extraction can still think at the requested level and return text.
pub(super) fn claude_reasoning_parts(
    model: &str,
    effort: Option<&str>,
    max_tokens: u32,
) -> (Option<ClaudeThinking>, Option<ClaudeOutputConfig>, u32) {
    let effort = normalized_claude_effort(effort);
    let Some(effort) = effort.as_deref() else {
        return (None, None, max_tokens);
    };
    let caps = jcode_provider_core::anthropic::anthropic_reasoning_caps(model);
    // Always-on thinking models (Opus 5.5, Fable 5.1) cannot disable thinking,
    // so `none` means the lowest supported effort, same mapping as the main
    // Claude runtime. Without this the early return below would drop the
    // effort control entirely and leave the model at its default effort.
    let effort = if effort == "none"
        && jcode_provider_core::anthropic::anthropic_thinking_always_on(model)
    {
        "low"
    } else {
        effort
    };
    if !caps.supports_reasoning_effort() || effort == "none" {
        return (None, None, max_tokens);
    }
    // Both controls are independent, like the runtime: models with both
    // (Opus 4.5) send output_config effort AND a manual budget.
    let output_config = caps.output_effort.then(|| {
        // Clamp levels the model doesn't accept, same ladder as the runtime.
        let resolved = if effort == "minimal" {
            "low"
        } else if matches!(effort, "max" | "xhigh") && !caps.xhigh_effort && !caps.max_effort {
            "high"
        } else if effort == "max" && !caps.max_effort {
            "xhigh"
        } else if effort == "xhigh" && !caps.xhigh_effort {
            "high"
        } else {
            effort
        };
        ClaudeOutputConfig {
            effort: resolved.to_string(),
        }
    });
    // Manual-thinking models need a concrete budget; adaptive-capable models
    // need the `thinking` field present (without it the request runs without
    // thinking and `output_config.effort` alone does nothing); others rely on
    // output_config above.
    let thinking = if caps.manual_thinking {
        let budget = match effort {
            "minimal" | "low" => CLAUDE_MIN_THINKING_BUDGET,
            "medium" => 4_096,
            "high" => 8_192,
            "xhigh" | "max" => 16_384,
            _ => return (None, output_config, max_tokens),
        };
        // The effort-selected budget wins over the configured response limit:
        // clamping it down to `max_tokens - 1` collapses every effort above
        // `low` into the 1,024 minimum. Keep the requested budget and raise
        // the request limit instead so the answer keeps room.
        Some(ClaudeThinking::Enabled {
            budget_tokens: budget,
        })
    } else if caps.adaptive_thinking {
        // Mirrors the runtime's adaptive thinking: the request carries
        // `thinking` so the configured effort actually enables it.
        Some(ClaudeThinking::Adaptive {
            display: Some("summarized"),
        })
    } else {
        None
    };
    let request_max_tokens = match &thinking {
        Some(ClaudeThinking::Enabled { budget_tokens }) => {
            max_tokens.max(budget_tokens + CLAUDE_THINKING_ANSWER_HEADROOM)
        }
        // Adaptive thinking has no budget: the request limit is unchanged.
        _ => max_tokens,
    };
    (thinking, output_config, request_max_tokens)
}

pub(super) fn normalized_memory_effort(raw: Option<String>) -> Option<String> {
    let effort = raw?.trim().to_string();
    (!effort.is_empty()).then_some(effort)
}

pub(super) fn normalized_claude_effort(raw: Option<&str>) -> Option<String> {
    let value = raw?.trim().to_ascii_lowercase();
    let value = crate::prompt::swarm_root_reasoning_effort(&value)
        .unwrap_or(&value)
        .trim()
        .to_ascii_lowercase();
    match value.as_str() {
        "" | "default" | "auto" => None,
        "off" | "disabled" => Some("none".to_string()),
        "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" => Some(value),
        _ => {
            crate::logging::warn(&format!(
                "Ignoring unsupported Anthropic sidecar reasoning effort '{value}'"
            ));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::normalized_memory_effort;

    #[test]
    fn normalized_memory_effort_only_trims_and_drops_blank() {
        for effort in ["off", "auto", "HiGh", "future-provider-effort-v9"] {
            assert_eq!(
                normalized_memory_effort(Some(format!(" \t{effort}\n "))).as_deref(),
                Some(effort)
            );
        }
        for raw in [None, Some(""), Some(" \t\n")] {
            assert_eq!(normalized_memory_effort(raw.map(str::to_string)), None);
        }
    }
}
