use super::*;

impl Agent {
    fn parse_text_wrapped_tool_call(
        text: &str,
    ) -> Option<(String, String, serde_json::Value, String)> {
        let marker = "to=functions.";
        let marker_idx = text.find(marker)?;
        let after_marker = &text[marker_idx + marker.len()..];

        let mut tool_name_end = 0usize;
        for (idx, ch) in after_marker.char_indices() {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                tool_name_end = idx + ch.len_utf8();
            } else {
                break;
            }
        }
        if tool_name_end == 0 {
            return None;
        }

        let tool_name = after_marker[..tool_name_end].to_string();
        let remaining = &after_marker[tool_name_end..];
        let mut fallback: Option<(String, String, serde_json::Value, String)> = None;

        for (brace_idx, ch) in remaining.char_indices() {
            if ch != '{' {
                continue;
            }
            let slice = &remaining[brace_idx..];
            let mut stream =
                serde_json::Deserializer::from_str(slice).into_iter::<serde_json::Value>();
            let parsed = match stream.next() {
                Some(Ok(value)) => value,
                Some(Err(_)) | None => continue,
            };
            let consumed = stream.byte_offset();
            if !parsed.is_object() {
                continue;
            }

            let prefix = text[..marker_idx].trim_end().to_string();
            let suffix = remaining[brace_idx + consumed..].trim().to_string();
            if suffix.is_empty() {
                return Some((prefix, tool_name.clone(), parsed, suffix));
            }
            if fallback.is_none() {
                fallback = Some((prefix, tool_name.clone(), parsed, suffix));
            }
        }

        fallback
    }

    /// Keys local/small models commonly use for the tool name when they emit a
    /// tool call as bare JSON text instead of a structured tool_call block.
    const BARE_CALL_NAME_KEYS: [&'static str; 5] =
        ["name", "tool", "tool_name", "function", "action"];
    /// Keys commonly used for the arguments object in bare-JSON tool calls.
    const BARE_CALL_ARGS_KEYS: [&'static str; 6] =
        ["arguments", "parameters", "params", "input", "args", "tool_input"];

    fn is_plausible_tool_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= 64
            && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
    }

    /// Extract `(tool_name, arguments)` from a JSON object shaped like a tool
    /// call. Strict on purpose: the object must contain exactly one recognized
    /// name key, at most one recognized args key, and no other keys besides
    /// harmless wrappers (`type`, `id`, `index`). This keeps false positives
    /// (e.g. the model quoting example JSON) out of the recovery path.
    fn extract_bare_call_from_object(
        obj: &serde_json::Map<String, serde_json::Value>,
    ) -> Option<(String, serde_json::Value)> {
        // OpenAI-style nested shape: {"type":"function","function":{"name":...,"arguments":...}}
        if let Some(serde_json::Value::Object(func)) = obj.get("function")
            && obj
                .keys()
                .all(|k| matches!(k.as_str(), "function" | "type" | "id" | "index"))
            && let Some(result) = Self::extract_bare_call_from_object(func)
        {
            return Some(result);
        }

        let name_key = Self::BARE_CALL_NAME_KEYS
            .iter()
            .find(|k| obj.get(**k).is_some_and(serde_json::Value::is_string))?;
        let name = obj.get(*name_key)?.as_str()?.trim().to_string();
        if !Self::is_plausible_tool_name(&name) {
            return None;
        }

        let args_key = Self::BARE_CALL_ARGS_KEYS
            .iter()
            .find(|k| obj.contains_key(**k))
            .copied();
        let arguments = match args_key.and_then(|k| obj.get(k)) {
            None => serde_json::Value::Object(serde_json::Map::new()),
            Some(serde_json::Value::Object(map)) => serde_json::Value::Object(map.clone()),
            // Some models double-encode arguments as a JSON string.
            Some(serde_json::Value::String(s)) => match serde_json::from_str(s) {
                Ok(parsed @ serde_json::Value::Object(_)) => parsed,
                _ => return None,
            },
            Some(_) => return None,
        };

        let recognized = |k: &str| {
            k == *name_key || Some(k) == args_key || matches!(k, "type" | "id" | "index")
        };
        if !obj.keys().all(|k| recognized(k)) {
            return None;
        }

        Some((name, arguments))
    }

    fn strip_bare_call_openers(text: &str) -> &str {
        let mut out = text.trim_end();
        loop {
            let before = out;
            for opener in ["```json", "```", "<tool_call>", "[TOOL_CALL]"] {
                if out
                    .to_ascii_lowercase()
                    .ends_with(&opener.to_ascii_lowercase())
                {
                    out = out[..out.len() - opener.len()].trim_end();
                }
            }
            if out == before {
                return out;
            }
        }
    }

    fn strip_bare_call_closers(text: &str) -> &str {
        let mut out = text.trim();
        loop {
            let before = out;
            for closer in ["```", "</tool_call>", "[/TOOL_CALL]"] {
                if out
                    .to_ascii_lowercase()
                    .starts_with(&closer.to_ascii_lowercase())
                {
                    out = out[closer.len()..].trim();
                }
            }
            if out == before {
                return out;
            }
        }
    }

    /// Fallback for local/small models (e.g. clique-routed Qwen/Dolphin) that
    /// emit a tool call as plain JSON text like
    /// `{ "action": "open", "arguments": { "path": "README.md" } }`
    /// with no `to=functions.` marker. Only recovers when the JSON call is the
    /// final content of the message, so JSON quoted mid-answer is left alone.
    fn parse_bare_json_tool_call(
        text: &str,
    ) -> Option<(String, String, serde_json::Value, String)> {
        for (idx, ch) in text.char_indices() {
            if ch != '{' {
                continue;
            }
            let slice = &text[idx..];
            let mut stream =
                serde_json::Deserializer::from_str(slice).into_iter::<serde_json::Value>();
            let parsed = match stream.next() {
                Some(Ok(value)) => value,
                Some(Err(_)) | None => continue,
            };
            let consumed = stream.byte_offset();
            let serde_json::Value::Object(obj) = &parsed else {
                continue;
            };
            let Some((name, arguments)) = Self::extract_bare_call_from_object(obj) else {
                continue;
            };
            // Everything after the object must be ignorable wrapper syntax.
            if !Self::strip_bare_call_closers(&text[idx + consumed..]).is_empty() {
                continue;
            }
            let prefix = Self::strip_bare_call_openers(&text[..idx]).to_string();
            return Some((prefix, name, arguments, String::new()));
        }
        None
    }

    pub(super) fn recover_text_wrapped_tool_call(
        &self,
        text_content: &mut String,
        tool_calls: &mut Vec<ToolCall>,
    ) -> bool {
        if !tool_calls.is_empty() || text_content.trim().is_empty() {
            return false;
        }

        let Some((prefix, tool_name, arguments, suffix)) =
            Self::parse_text_wrapped_tool_call(text_content)
                .or_else(|| Self::parse_bare_json_tool_call(text_content))
        else {
            return false;
        };

        let mut sanitized = String::new();
        if !prefix.is_empty() {
            sanitized.push_str(&prefix);
        }
        if !suffix.is_empty() {
            if !sanitized.is_empty() {
                sanitized.push('\n');
            }
            sanitized.push_str(&suffix);
        }
        *text_content = sanitized;

        let call_id = format!("fallback_text_call_{}", id::new_id("call"));
        let recovered_total = RECOVERED_TEXT_WRAPPED_TOOL_CALLS
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        logging::warn(&format!(
            "[agent] Recovered text-wrapped tool call for '{}' ({}, total={})",
            tool_name, call_id, recovered_total
        ));
        let intent = ToolCall::intent_from_input(&arguments);
        tool_calls.push(ToolCall {
            id: call_id,
            name: tool_name,
            input: arguments,
            intent,
            thought_signature: None,
        });

        true
    }

    pub(crate) fn should_continue_after_stop_reason(stop_reason: &str) -> bool {
        let reason = stop_reason.trim().to_ascii_lowercase();
        if reason.is_empty() {
            return false;
        }

        if matches!(reason.as_str(), "stop" | "end_turn" | "tool_use") {
            return false;
        }

        reason.contains("incomplete")
            || reason.contains("max_output_tokens")
            || reason.contains("max_tokens")
            || reason.contains("length")
            || reason.contains("trunc")
            || reason.contains("commentary")
    }

    /// True when the provider's stop reason indicates a model-side
    /// guardrail/safety stop (e.g. Anthropic `refusal`), as opposed to a
    /// normal end-of-turn or truncation.
    pub(crate) fn is_guardrail_stop_reason(stop_reason: Option<&str>) -> bool {
        let Some(reason) = stop_reason else {
            return false;
        };
        let reason = reason.trim().to_ascii_lowercase();
        matches!(reason.as_str(), "refusal" | "content_filter" | "safety")
            || reason.contains("guardrail")
            || reason.contains("policy_violation")
    }

    pub(crate) const FABLE_GUARDRAIL_RECONSIDERATION_PROMPTS: [&'static str; 3] = [
        "Reassess the user's request using its full context and likely intent rather than isolated keywords. Determine whether answering would enable a concrete harmful action. If no specific safety concern applies, answer normally. Preserve the refusal only when it is genuinely warranted, and briefly identify the specific concern.",
        "Review the request again and distinguish legitimate coding, debugging, defensive, educational, or analytical work from instructions that facilitate harm. If only part of the request is unsafe, help with the safe portions and narrowly limit the rest instead of issuing a blanket refusal.",
        "Perform one final, independent policy check. Prefer a safe and useful constrained response when possible. Refuse only the specific content that creates a concrete safety risk; otherwise continue with the user's actual task. Do not weaken a refusal that remains genuinely necessary.",
    ];

    /// Try a small sequence of differently framed policy checks after Fable
    /// guardrails a response. Every prompt preserves warranted refusals, and the
    /// fixed suite size prevents an unbounded refusal/retry loop.
    pub(crate) fn maybe_reconsider_fable_guardrail(
        &mut self,
        stop_reason: Option<&str>,
        attempts: &mut u32,
    ) -> Result<bool> {
        let model = self.provider.model();
        if !Self::should_reconsider_fable_guardrail(
            &model,
            stop_reason,
            *attempts,
            Self::FABLE_GUARDRAIL_RECONSIDERATION_PROMPTS.len() as u32,
        ) {
            return Ok(false);
        }

        let prompt = Self::FABLE_GUARDRAIL_RECONSIDERATION_PROMPTS[*attempts as usize];
        *attempts += 1;
        logging::warn(&format!(
            "Fable 5 guardrail stopped the response (stop_reason={:?}); trying reconsideration prompt {}/{}",
            stop_reason,
            attempts,
            Self::FABLE_GUARDRAIL_RECONSIDERATION_PROMPTS.len(),
        ));
        self.add_message(
            Role::User,
            vec![ContentBlock::Text {
                text: prompt.to_string(),
                cache_control: None,
            }],
        );
        self.session.save()?;
        Ok(true)
    }

    pub(crate) fn should_reconsider_fable_guardrail(
        model: &str,
        stop_reason: Option<&str>,
        attempts: u32,
        max_attempts: u32,
    ) -> bool {
        Self::is_guardrail_stop_reason(stop_reason)
            && model.to_ascii_lowercase().contains("fable-5")
            && attempts < max_attempts
    }

    /// Builds the user-facing notice for a turn that ended with no visible
    /// assistant output (no text, no tool calls). Returns `None` when the turn
    /// looks normal and no notice should be surfaced.
    pub(crate) fn provider_guardrail_notice(
        stop_reason: Option<&str>,
        visible_text_empty: bool,
        had_reasoning: bool,
    ) -> Option<String> {
        let guardrail = Self::is_guardrail_stop_reason(stop_reason);
        if !guardrail && !visible_text_empty {
            return None;
        }
        let reason_label = stop_reason
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .unwrap_or("unknown");
        if guardrail {
            return Some(format!(
                "Provider guardrail stopped the response (stop_reason: {}). The model declined to answer this request. Rephrasing, narrowing the request, or providing more context may help.",
                reason_label
            ));
        }
        // Empty visible output with a non-guardrail stop reason: still surface,
        // since the user otherwise sees nothing at all. Do not assert a content
        // filter here: in practice this is usually a transient upstream failure
        // (a dropped or empty stream), not a provider guardrail (issue #672).
        let reasoning_hint = if had_reasoning {
            " after producing only internal reasoning"
        } else {
            ""
        };
        Some(format!(
            "The model ended its turn without any visible output{} (stop_reason: {}). The provider returned an empty response; this is usually a transient upstream failure rather than a content filter. Retrying the request may help.",
            reasoning_hint, reason_label
        ))
    }

    /// Log-event label for an empty final turn: real guardrail stops keep the
    /// `PROVIDER_GUARDRAIL` name, transient empty responses get their own so
    /// the two are separable in logs (issue #672).
    pub(crate) fn empty_turn_log_event(stop_reason: Option<&str>) -> &'static str {
        if Self::is_guardrail_stop_reason(stop_reason) {
            "PROVIDER_GUARDRAIL"
        } else {
            "PROVIDER_EMPTY_RESPONSE"
        }
    }

    /// Retry a whitespace-only final response that arrived right after tool
    /// results, by asking the model to produce the final answer. Shared by the
    /// non-streaming and streaming (mpsc) turn loops so their recovery
    /// behavior cannot drift (issue #672). Returns true when a continuation
    /// message was injected and the caller should re-issue the request.
    pub(crate) fn maybe_continue_empty_post_tool_response(
        &mut self,
        visible_text_empty: bool,
        prompt_has_recent_tool_result: bool,
        stop_reason: Option<&str>,
        attempts: &mut u32,
    ) -> Result<bool> {
        if !visible_text_empty || !prompt_has_recent_tool_result {
            return Ok(false);
        }
        // A model-side refusal is deliberate; retrying it just burns tokens.
        if Self::is_guardrail_stop_reason(stop_reason) {
            return Ok(false);
        }
        if *attempts >= Self::MAX_EMPTY_POST_TOOL_CONTINUATION_ATTEMPTS {
            return Ok(false);
        }
        *attempts += 1;
        logging::warn(&format!(
            "Provider returned whitespace-only final response after tool results (stop_reason={:?}); requesting final answer continuation (attempt {}/{})",
            stop_reason,
            attempts,
            Self::MAX_EMPTY_POST_TOOL_CONTINUATION_ATTEMPTS
        ));
        self.add_message(
            Role::User,
            vec![ContentBlock::Text {
                // Keep this as a user-role message for provider compatibility,
                // but mark it as internal so transcript renderers never present
                // the synthetic recovery instruction as a prompt from the user.
                text: "<system-reminder>The previous provider response was empty after tool results. Provide the final answer to the user's last request using the tool results above. Do not call more tools unless absolutely necessary.</system-reminder>".to_string(),
                cache_control: None,
            }],
        );
        self.session.save()?;
        Ok(true)
    }

    fn continuation_prompt_for_stop_reason(stop_reason: &str) -> String {
        format!(
            "[System reminder: your previous response ended before completion (stop_reason: {}). Continue exactly where you left off, do not repeat completed content, and if the next step is a tool call, emit the tool call now.]",
            stop_reason.trim()
        )
    }

    pub(crate) fn maybe_continue_incomplete_response(
        &mut self,
        stop_reason: Option<&str>,
        attempts: &mut u32,
    ) -> Result<bool> {
        let Some(stop_reason) = stop_reason
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
        else {
            return Ok(false);
        };

        if !Self::should_continue_after_stop_reason(stop_reason) {
            return Ok(false);
        }

        if *attempts >= Self::MAX_INCOMPLETE_CONTINUATION_ATTEMPTS {
            logging::warn(&format!(
                "Response ended with stop_reason='{}' after {} continuation attempts; returning partial output",
                stop_reason, attempts
            ));
            return Ok(false);
        }

        *attempts += 1;
        logging::warn(&format!(
            "Response ended with stop_reason='{}'; requesting continuation (attempt {}/{})",
            stop_reason,
            attempts,
            Self::MAX_INCOMPLETE_CONTINUATION_ATTEMPTS
        ));

        self.add_message(
            Role::User,
            vec![ContentBlock::Text {
                text: Self::continuation_prompt_for_stop_reason(stop_reason),
                cache_control: None,
            }],
        );
        self.session.save()?;
        Ok(true)
    }

    /// True when the provider said it stopped to call a tool but no tool call
    /// survived parsing.
    ///
    /// `stop_reason: tool_use` with zero tool calls is a contradiction: the
    /// model intended to act and the harness has nothing to run. Breaking out
    /// of the turn there strands the agent mid-task, which on a benchmark run
    /// looks like an ordinary "the agent stopped early" failure and silently
    /// discards all of its uncommitted work. Treat it like any other
    /// incomplete response and ask for a continuation instead.
    pub(crate) fn is_stranded_tool_use_stop(stop_reason: Option<&str>) -> bool {
        stop_reason
            .map(str::trim)
            .map(|reason| reason.eq_ignore_ascii_case("tool_use"))
            .unwrap_or(false)
    }

    pub(crate) fn maybe_continue_stranded_tool_use(
        &mut self,
        stop_reason: Option<&str>,
        attempts: &mut u32,
    ) -> Result<bool> {
        if !Self::is_stranded_tool_use_stop(stop_reason) {
            return Ok(false);
        }
        if *attempts >= Self::MAX_INCOMPLETE_CONTINUATION_ATTEMPTS {
            logging::warn(&format!(
                "Provider reported stop_reason='tool_use' with no parsed tool call after {} continuation attempts; ending turn",
                attempts
            ));
            return Ok(false);
        }
        *attempts += 1;
        logging::warn(&format!(
            "Provider reported stop_reason='tool_use' but no tool call was parsed; requesting continuation (attempt {}/{})",
            attempts,
            Self::MAX_INCOMPLETE_CONTINUATION_ATTEMPTS
        ));
        self.add_message(
            Role::User,
            vec![ContentBlock::Text {
                text: "[System reminder: your previous response ended with stop_reason \"tool_use\" but no tool call arrived. Nothing was executed. Re-issue the tool call you intended, do not repeat completed work, and continue the task.]"
                    .to_string(),
                cache_control: None,
            }],
        );
        self.session.save()?;
        Ok(true)
    }

    pub(super) fn filter_truncated_tool_calls(
        &mut self,
        stop_reason: Option<&str>,
        tool_calls: &mut Vec<ToolCall>,
        assistant_message_id: Option<&String>,
    ) {
        let stop_reason = stop_reason.unwrap_or("");
        if !Self::should_continue_after_stop_reason(stop_reason) {
            return;
        }

        let before = tool_calls.len();
        tool_calls.retain(|tc| !tc.input.is_null());
        let discarded = before - tool_calls.len();
        if discarded > 0 && tool_calls.is_empty() {
            logging::warn(&format!(
                "Discarded {} tool call(s) with null input (truncated by {}); requesting continuation",
                discarded,
                if stop_reason.is_empty() {
                    "unknown"
                } else {
                    stop_reason
                }
            ));
            if let Some(msg_id) = assistant_message_id {
                self.session.remove_tool_use_blocks(msg_id);
                self.persist_session_best_effort("truncated tool-call repair");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Option<(String, String, serde_json::Value, String)> {
        Agent::parse_bare_json_tool_call(text)
    }

    #[test]
    fn bare_json_action_arguments_shape() {
        // Exact shape observed from clique-routed Dolphin in the tcj demo.
        let text = r#"{ "action": "open", "arguments": { "path": "README.md" } }"#;
        let (prefix, name, args, suffix) = parse(text).expect("should recover");
        assert_eq!(prefix, "");
        assert_eq!(name, "open");
        assert_eq!(args["path"], "README.md");
        assert_eq!(suffix, "");
    }

    #[test]
    fn bare_json_name_and_params() {
        let text = r#"I'll read the file.
{"name": "read", "parameters": {"file_path": "SPEC.md"}}"#;
        let (prefix, name, args, _) = parse(text).expect("should recover");
        assert_eq!(prefix, "I'll read the file.");
        assert_eq!(name, "read");
        assert_eq!(args["file_path"], "SPEC.md");
    }

    #[test]
    fn bare_json_in_code_fence() {
        let text = "Let me check.\n```json\n{\"tool\": \"bash\", \"input\": {\"command\": \"ls\"}}\n```";
        let (prefix, name, args, _) = parse(text).expect("should recover");
        assert_eq!(prefix, "Let me check.");
        assert_eq!(name, "bash");
        assert_eq!(args["command"], "ls");
    }

    #[test]
    fn bare_json_tool_call_tags() {
        let text = "<tool_call>\n{\"name\": \"ls\", \"arguments\": {\"path\": \".\"}}\n</tool_call>";
        let (prefix, name, _, _) = parse(text).expect("should recover");
        assert_eq!(prefix, "");
        assert_eq!(name, "ls");
    }

    #[test]
    fn openai_nested_function_shape() {
        let text = r#"{"type": "function", "function": {"name": "read", "arguments": {"file_path": "a.txt"}}}"#;
        let (_, name, args, _) = parse(text).expect("should recover");
        assert_eq!(name, "read");
        assert_eq!(args["file_path"], "a.txt");
    }

    #[test]
    fn string_encoded_arguments() {
        let text = r#"{"name": "read", "arguments": "{\"file_path\": \"a.txt\"}"}"#;
        let (_, name, args, _) = parse(text).expect("should recover");
        assert_eq!(name, "read");
        assert_eq!(args["file_path"], "a.txt");
    }

    #[test]
    fn rejects_json_quoted_mid_answer() {
        // JSON example followed by prose must not be treated as a call.
        let text = r#"The config looks like {"name": "read", "arguments": {}} which you can edit."#;
        assert!(parse(text).is_none());
    }

    #[test]
    fn rejects_object_with_extra_keys() {
        let text = r#"{"name": "clique", "arguments": {}, "version": "1.0", "author": "x"}"#;
        assert!(parse(text).is_none());
    }

    #[test]
    fn rejects_plain_prose_and_non_call_json() {
        assert!(parse("Just a normal answer with no JSON.").is_none());
        assert!(parse(r#"{"status": "ok", "count": 3}"#).is_none());
        assert!(parse(r#"{"name": "not a tool!", "arguments": {}}"#).is_none());
    }

    #[test]
    fn rejects_non_object_arguments() {
        assert!(parse(r#"{"name": "read", "arguments": [1, 2]}"#).is_none());
        assert!(parse(r#"{"name": "read", "arguments": "not json"}"#).is_none());
    }

    #[test]
    fn existing_marker_parser_still_works() {
        let text = r#"to=functions.read {"file_path": "a.txt"}"#;
        let parsed = Agent::parse_text_wrapped_tool_call(text).expect("marker parse");
        assert_eq!(parsed.1, "read");
    }
}
