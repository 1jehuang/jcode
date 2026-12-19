use super::*;

/// Totals for the assistant rounds recorded during this invocation, including
/// tool rounds and auto-pokes. Live `tokens` snapshots can repeat or be revised.
#[derive(Debug, Serialize)]
pub(super) struct RunUsage {
    input_tokens: u64,
    output_tokens: u64,
    prompt_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    /// Estimated metered API value in billionths of a USD, not a bill.
    #[serde(skip_serializing_if = "Option::is_none")]
    metered_cost_nanos: Option<u64>,
}

impl RunUsage {
    pub(super) fn collect(
        agent: &crate::agent::Agent,
        provider: &dyn crate::provider::Provider,
        start: usize,
    ) -> Option<Self> {
        // Remote agent loops can expose just the final answer locally.
        if provider.owns_agent_loop() || provider.relays_remote_agent_activity() {
            return None;
        }
        Self::from_messages(agent.messages(), start)
    }

    fn from_messages(messages: &[session::StoredMessage], start: usize) -> Option<Self> {
        let mut rounds = messages
            .get(start..)?
            .iter()
            .filter(|row| row.role == crate::message::Role::Assistant)
            .peekable();
        rounds.peek()?;
        let mut totals = Self {
            input_tokens: 0,
            output_tokens: 0,
            prompt_tokens: Some(0),
            cache_read_input_tokens: Some(0),
            cache_creation_input_tokens: Some(0),
            metered_cost_nanos: Some(0),
        };
        // A partial sum is not a total. Preserve unknowns independently per metric.
        let add = |total: Option<u64>, count: Option<u64>| total?.checked_add(count?);
        for row in rounds {
            let usage = row.token_usage.as_ref().filter(|usage| !usage.partial)?;
            totals.input_tokens = totals.input_tokens.checked_add(usage.input_tokens)?;
            totals.output_tokens = totals.output_tokens.checked_add(usage.output_tokens)?;
            totals.prompt_tokens = add(totals.prompt_tokens, usage.prompt_tokens);
            totals.cache_read_input_tokens = add(
                totals.cache_read_input_tokens,
                usage.cache_read_input_tokens,
            );
            totals.cache_creation_input_tokens = add(
                totals.cache_creation_input_tokens,
                usage.cache_creation_input_tokens,
            );
            totals.metered_cost_nanos = add(totals.metered_cost_nanos, usage.metered_cost_nanos);
        }
        Some(totals)
    }
}

pub(super) fn emit_ndjson_event(
    stdout: &mut impl Write,
    state: &mut NdjsonRunState,
    event: crate::protocol::ServerEvent,
) -> Result<()> {
    use crate::protocol::ServerEvent;

    match unwrap_turn_event(event) {
        ServerEvent::TextDelta { text } => {
            state.text.push_str(&text);
            write_json_line(
                stdout,
                &serde_json::json!({ "type": "text_delta", "text": text }),
            )
        }
        ServerEvent::TextReplace { text } => {
            state.text = text.clone();
            write_json_line(
                stdout,
                &serde_json::json!({ "type": "text_replace", "text": text }),
            )
        }
        ServerEvent::TextSuffixReplace { old_text, new_text } => {
            crate::message::replace_text_suffix(&mut state.text, &old_text, &new_text);
            write_json_line(
                stdout,
                &serde_json::json!({
                    "type": "text_suffix_replace", "old_text": old_text, "new_text": new_text,
                }),
            )
        }
        ServerEvent::ToolStart { id, name } => write_json_line(
            stdout,
            &serde_json::json!({ "type": "tool_start", "id": id, "name": name }),
        ),
        ServerEvent::ToolInput { delta, .. } => write_json_line(
            stdout,
            &serde_json::json!({ "type": "tool_input", "delta": delta }),
        ),
        ServerEvent::ToolExec { id, name } => write_json_line(
            stdout,
            &serde_json::json!({ "type": "tool_exec", "id": id, "name": name }),
        ),
        ServerEvent::ToolDone {
            id,
            name,
            output,
            error,
        } => write_json_line(
            stdout,
            &serde_json::json!({
                "type": "tool_done",
                "id": id,
                "name": name,
                "output": output,
                "error": error,
            }),
        ),
        ServerEvent::TokenUsage {
            input,
            output,
            prompt_tokens,
            cache_read_input,
            cache_creation_input,
            cache_write_ttls,
            pricing,
            ..
        } => {
            let mut snapshot = serde_json::json!({
                "type": "tokens",
                "input": input,
                "output": output,
                "cache_read_input": cache_read_input,
                "cache_creation_input": cache_creation_input,
            });
            if let Some(ttls) = cache_write_ttls {
                snapshot["cache_write_ttls"] = serde_json::json!(ttls);
            }
            if let Some(prompt) = prompt_tokens {
                snapshot["prompt_tokens"] = prompt.into();
            }
            if let Some(pricing) = pricing {
                snapshot["pricing"] = serde_json::to_value(pricing)?;
            }
            write_json_line(stdout, &snapshot)
        }
        ServerEvent::ServiceTierReported { requested, tier } => {
            state.requested_service_tier = requested.clone();
            state.served_service_tier = Some(tier.clone());
            write_json_line(
                stdout,
                &serde_json::json!({
                    "type": "service_tier",
                    "requested": requested,
                    "tier": tier,
                    "report_status": state.service_tier_report_status(),
                }),
            )
        }
        ServerEvent::ConnectionType { connection, .. } => {
            state.connection_type = Some(connection.clone());
            write_json_line(
                stdout,
                &serde_json::json!({ "type": "connection_type", "connection": connection }),
            )
        }
        ServerEvent::ConnectionPhase { phase } => {
            state.connection_phase = Some(phase.clone());
            write_json_line(
                stdout,
                &serde_json::json!({ "type": "connection_phase", "phase": phase }),
            )
        }
        ServerEvent::StatusDetail { detail } => {
            state.status_detail = Some(detail.clone());
            write_json_line(
                stdout,
                &serde_json::json!({ "type": "status_detail", "detail": detail }),
            )
        }
        ServerEvent::MessageEnd { stop_reason } => write_json_line(
            stdout,
            &serde_json::json!({ "type": "message_end", "stop_reason": stop_reason }),
        ),
        ServerEvent::UpstreamProvider {
            provider,
            model,
            auth_method,
        } => {
            let mut event =
                serde_json::json!({ "type": "upstream_provider", "provider": provider });
            if let Some(model) = model {
                event["model"] = serde_json::json!(model);
                if let Some(method) = auth_method {
                    event["auth_method"] = serde_json::json!(method);
                }
            } else {
                state.upstream_provider = Some(provider.clone());
            }
            write_json_line(stdout, &event)
        }
        ServerEvent::SessionId { session_id } => {
            state.session_id = Some(session_id.clone());
            write_json_line(
                stdout,
                &serde_json::json!({ "type": "session", "session_id": session_id }),
            )
        }
        ServerEvent::Compaction {
            trigger,
            pre_tokens,
            messages_dropped,
            post_tokens,
            tokens_saved,
            duration_ms,
            messages_compacted,
            summary_chars,
            active_messages,
        } => write_json_line(
            stdout,
            &serde_json::json!({
                "type": "compaction",
                "trigger": trigger,
                "pre_tokens": pre_tokens,
                "messages_dropped": messages_dropped,
                "post_tokens": post_tokens,
                "tokens_saved": tokens_saved,
                "duration_ms": duration_ms,
                "messages_compacted": messages_compacted,
                "summary_chars": summary_chars,
                "active_messages": active_messages,
            }),
        ),
        ServerEvent::MemoryInjected {
            count,
            prompt_chars,
            computed_age_ms,
            ..
        } => write_json_line(
            stdout,
            &serde_json::json!({
                "type": "memory_injected",
                "count": count,
                "prompt_chars": prompt_chars,
                "computed_age_ms": computed_age_ms,
            }),
        ),
        ServerEvent::Interrupted => {
            write_json_line(stdout, &serde_json::json!({ "type": "interrupted" }))
        }
        ServerEvent::SoftInterruptInjected {
            content,
            display_role,
            point,
            tools_skipped,
            client_ids,
        } => write_json_line(
            stdout,
            &serde_json::json!({
                "type": "soft_interrupt_injected",
                "content": content,
                "display_role": display_role,
                "point": point,
                "tools_skipped": tools_skipped,
                "client_ids": client_ids,
            }),
        ),
        ServerEvent::BatchProgress { progress } => write_json_line(
            stdout,
            &serde_json::json!({ "type": "batch_progress", "progress": progress }),
        ),
        ServerEvent::Error {
            message,
            retry_after_secs,
            ..
        } => write_json_line(
            stdout,
            &serde_json::json!({
                "type": "error",
                "message": message,
                "retry_after_secs": retry_after_secs,
            }),
        ),
        ServerEvent::Ack { .. } | ServerEvent::Done { .. } | ServerEvent::Pong { .. } => Ok(()),
        _ => Ok(()),
    }
}

pub(super) fn write_json_line(stdout: &mut impl Write, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut *stdout, value)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}

#[cfg(test)]
mod usage_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn run_usage_excludes_resumed_history_and_preserves_provider_prompt_counts() {
        let rows: Vec<session::StoredMessage> = serde_json::from_value(json!([
            {"id":"old", "role":"assistant", "content":[],
             "token_usage":{"input_tokens":999,"output_tokens":999}},
            {"id":"q", "role":"user", "content":[]},
            {"id":"tool", "role":"assistant", "content":[],
             "token_usage":{"input_tokens":10,"output_tokens":3,"prompt_tokens":25,
                 "cache_read_input_tokens":10,"cache_creation_input_tokens":5,"metered_cost_nanos":12}},
            {"id":"result", "role":"user", "content":[]},
            {"id":"answer", "role":"assistant", "content":[],
             "token_usage":{"input_tokens":40,"output_tokens":8,"prompt_tokens":40,
                 "cache_read_input_tokens":20,"cache_creation_input_tokens":0,"metered_cost_nanos":30}}
        ]))
        .unwrap();
        let usage = RunUsage::from_messages(&rows, 1).unwrap();
        assert_eq!(
            json!(usage),
            json!({
                "input_tokens":50,"output_tokens":11,"prompt_tokens":65,
                "cache_read_input_tokens":30,"cache_creation_input_tokens":5,"metered_cost_nanos":42
            })
        );
        assert!(RunUsage::from_messages(&rows, rows.len()).is_none());
    }

    #[test]
    fn run_usage_never_reports_a_partial_or_overflowed_sum_as_a_total() {
        let mut rows: Vec<session::StoredMessage> = serde_json::from_value(json!([
            {"id":"first", "role":"assistant", "content":[],
             "token_usage":{"input_tokens":5,"output_tokens":1,"cache_creation_input_tokens":0}},
            {"id":"second", "role":"assistant", "content":[],
             "token_usage":{"input_tokens":10,"output_tokens":2,"prompt_tokens":15,
                 "cache_read_input_tokens":5,"cache_creation_input_tokens":0,"metered_cost_nanos":42}}
        ]))
        .unwrap();
        let usage = RunUsage::from_messages(&rows, 0).unwrap();
        assert_eq!(usage.prompt_tokens, None);
        assert_eq!(usage.cache_read_input_tokens, None);
        assert_eq!(usage.cache_creation_input_tokens, Some(0));
        assert!(json!(usage).get("metered_cost_nanos").is_none());
        let first = rows[0].token_usage.as_mut().unwrap();
        first.cache_creation_input_tokens = None;
        first.input_tokens = 0;
        first.output_tokens = 0;
        first.metered_cost_nanos = Some(0);
        let zero = RunUsage::from_messages(&rows[..1], 0).unwrap();
        assert_eq!(zero.input_tokens, 0);
        assert_eq!(zero.metered_cost_nanos, Some(0));
        rows[0].token_usage.as_mut().unwrap().metered_cost_nanos = Some(u64::MAX);
        assert_eq!(
            RunUsage::from_messages(&rows, 0)
                .unwrap()
                .metered_cost_nanos,
            None
        );
        rows[0].token_usage.as_mut().unwrap().input_tokens = u64::MAX;
        assert!(RunUsage::from_messages(&rows, 0).is_none());
        rows[0].token_usage.as_mut().unwrap().input_tokens = 0;
        rows[0].token_usage.as_mut().unwrap().partial = true;
        assert!(RunUsage::from_messages(&rows, 0).is_none());
        rows[0].token_usage = None;
        assert!(RunUsage::from_messages(&rows, 0).is_none());
    }

    #[test]
    fn ndjson_token_snapshots_are_not_accumulated_or_assigned_a_default_ttl() {
        let mut state = NdjsonRunState::default();
        let mut bytes = Vec::new();
        for ttls in [
            Some(crate::message::CacheWriteTtls {
                five_minutes: 2,
                one_hour: 3,
            }),
            None,
        ] {
            emit_ndjson_event(
                &mut bytes,
                &mut state,
                crate::protocol::ServerEvent::TokenUsage {
                    prompt_tokens: None,
                    input: 10,
                    output: 4,
                    cache_read_input: None,
                    cache_creation_input: Some(5),
                    cache_write_ttls: ttls,
                    pricing: None,
                    effective_budget: None,
                },
            )
            .unwrap();
        }
        let events: Vec<serde_json::Value> = serde_json::Deserializer::from_slice(&bytes)
            .into_iter()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            events[0]["cache_write_ttls"],
            json!({"five_minutes":2,"one_hour":3})
        );
        assert!(events[1].get("cache_write_ttls").is_none());
        assert_eq!(events[1]["input"], 10);
        assert_eq!(events[1]["cache_creation_input"], 5);
        assert!(events[1].get("prompt_tokens").is_none());
        assert!(events[1].get("pricing").is_none());
    }
}
