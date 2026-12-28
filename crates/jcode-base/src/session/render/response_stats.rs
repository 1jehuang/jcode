//! Aggregate persisted provider calls, not rendered rows (tool-only calls may
//! render no assistant row). Work over the full record even for a compacted view.
use super::{ContentBlock, RenderedMessage, Role};
use jcode_session_types::{ResponseStats, StoredMessage};

pub(super) fn is_user_prompt(message: &StoredMessage) -> bool {
    matches!(message.role, Role::User)
        && jcode_session_types::transcript::is_human(super::super::display_role(message))
        && !super::is_internal_system_reminder(message)
        && message.content.iter().any(|block| match block {
            ContentBlock::Text { text, .. } => {
                !text.trim().is_empty() && super::parse_attached_image_label(text).is_none()
            }
            ContentBlock::Image { .. } | ContentBlock::Video { .. } => true,
            _ => false,
        })
        // Tool-result rows can include synthetic text and images. They are a
        // continuation of the same turn, not another human prompt.
        && !message.content.iter().any(|block| matches!(block, ContentBlock::ToolResult { .. }))
}

#[cfg(test)]
pub(super) fn attach(messages: &[StoredMessage], rendered: &mut [RenderedMessage]) {
    attach_with_coverage(messages, &Default::default(), rendered);
}

pub(super) fn attach_with_coverage(
    messages: &[StoredMessage],
    omitted_response_after: &std::collections::BTreeSet<String>,
    rendered: &mut [RenderedMessage],
) {
    let row_by_stored_index: std::collections::HashMap<_, _> = rendered
        .iter()
        .enumerate()
        .filter(|(_, row)| row.role == "assistant")
        .filter_map(|(i, row)| row.stored_index.map(|stored| (stored, i)))
        .collect();
    let mut start = 0;
    for end in 0..=messages.len() {
        if end == messages.len() || is_user_prompt(&messages[end]) {
            // An omitted call can follow a prompt or tool result. Looking only
            // at assistant rows would make the other calls look complete.
            if omitted_response_after.is_empty()
                || !messages[start..end]
                    .iter()
                    .any(|m| omitted_response_after.contains(&m.id))
            {
                attach_turn(messages, start, end, rendered, &row_by_stored_index);
            }
            start = end;
        }
    }
}

fn attach_turn(
    messages: &[StoredMessage],
    start: usize,
    end: usize,
    rendered: &mut [RenderedMessage],
    row_by_stored_index: &std::collections::HashMap<usize, usize>,
) {
    let assistants: Vec<_> = (start..end)
        .filter(|&i| matches!(messages[i].role, Role::Assistant))
        .collect();
    let Some(&last) = assistants.last() else {
        return;
    };
    // A pending tool call is not a completed response. Do not attach its usage
    // to an earlier visible assistant row, even when the pending call is hidden.
    if messages[last]
        .content
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolUse { .. }))
    {
        return;
    }
    let Some(&row_index) = row_by_stored_index.get(&last) else {
        return;
    };
    let row = &mut rendered[row_index];
    // A last-response mirror cannot cover any metric for the whole turn,
    // even when it reports complete counters, cache usage and a receipt.
    let sum = |field: fn(&jcode_session_types::StoredTokenUsage) -> Option<u64>| {
        assistants.iter().try_fold(0u64, |total, &i| {
            let usage = messages[i]
                .token_usage
                .as_ref()
                .filter(|u| !u.response_only)?;
            total.checked_add(field(usage)?)
        })
    };
    // Partial records can have zero placeholders. Never reconstruct prompts
    // or prices from the current model, or sum only the rounds that have them.
    let input_tokens = sum(|usage| (!usage.partial).then_some(usage.input_tokens));
    let output_tokens = sum(|usage| (!usage.partial).then_some(usage.output_tokens));
    let (prompt_tokens, metered_cost_nanos) = if input_tokens.is_some() && output_tokens.is_some() {
        (
            sum(|usage| usage.prompt_tokens),
            sum(|usage| usage.response_cost_nanos()),
        )
    } else {
        (None, None)
    };
    let stats = ResponseStats {
        duration_secs: None,
        input_tokens,
        output_tokens,
        prompt_tokens,
        metered_cost_nanos,
        // Cache fields have their own independent presence information.
        cache_read_tokens: sum(|usage| usage.cache_read_input_tokens),
        cache_creation_tokens: sum(|usage| usage.cache_creation_input_tokens),
    };
    if stats != ResponseStats::default() {
        row.response_stats = Some(stats);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jcode_session_types::StoredTokenUsage;

    fn text(role: Role, text: &str, usage: Option<StoredTokenUsage>) -> StoredMessage {
        StoredMessage {
            id: String::new(),
            role,
            content: vec![ContentBlock::Text {
                text: text.into(),
                cache_control: None,
            }]
            .into(),
            display_role: None,
            timestamp: None,
            tool_duration_ms: None,
            token_usage: usage,
        }
    }
    fn usage(input: u64) -> Option<StoredTokenUsage> {
        Some(StoredTokenUsage {
            prompt_tokens: None,
            input_tokens: input,
            output_tokens: 2,
            cache_read_input_tokens: Some(3),
            cache_creation_input_tokens: Some(4),
            request_elapsed_ms: None,
            partial: false,
            response_only: false,
            unpriced: false,
            metered_cost_nanos: None,
        })
    }
    fn row(index: usize) -> RenderedMessage {
        RenderedMessage {
            role: "assistant".into(),
            content: "answer".into(),
            stored_index: Some(index),
            tool_calls: vec![],
            tool_data: None,
            response_stats: None,
            tool_duration_ms: None,
        }
    }
    fn tool_call(message: &mut StoredMessage) {
        message.content = vec![ContentBlock::ToolUse {
            id: "tool".into(),
            name: "read".into(),
            input: serde_json::json!({}),
            thought_signature: None,
        }]
        .into();
    }

    #[test]
    fn response_stats_aggregate_hidden_tool_rounds_and_separate_user_turns() {
        let mut messages = vec![
            text(Role::User, "first", None),
            text(Role::Assistant, "", usage(10)),
            text(Role::User, "", None),
            text(Role::Assistant, "answer", usage(20)),
            text(Role::User, "next", None),
            text(Role::Assistant, "answer", usage(40)),
        ];
        tool_call(&mut messages[1]);
        // Separate cache counts on one provider, already included in input on
        // the next. Neither convention can be applied to the whole turn.
        for (index, prompt, nanos) in [(1, 17, 3), (3, 20, 5)] {
            let usage = messages[index].token_usage.as_mut().unwrap();
            usage.prompt_tokens = Some(prompt);
            usage.metered_cost_nanos = Some(nanos);
        }
        messages[2].content = vec![ContentBlock::ToolResult {
            tool_use_id: "tool".into(),
            content: "result".into(),
            is_error: None,
        }]
        .into();
        messages[2].tool_duration_ms = Some(1234);
        let mut rows = vec![row(3), row(5)];
        attach(&messages, &mut rows);
        let first = rows[0].response_stats.as_ref().unwrap();
        assert_eq!(first.input_tokens, Some(30));
        assert_eq!(first.output_tokens, Some(4));
        assert_eq!(first.prompt_tokens, Some(37));
        assert_eq!(first.metered_cost_nanos, Some(8));
        assert_eq!(first.cache_read_tokens, Some(6));
        assert_eq!(first.cache_creation_tokens, Some(8));
        assert_eq!(first.duration_secs, None);
        let next = rows[1].response_stats.as_ref().unwrap();
        assert_eq!(next.input_tokens, Some(40));
        assert_eq!(next.prompt_tokens, None);
        assert_eq!(next.metered_cost_nanos, None);
        // A compacted rendering still includes all calls in the visible turn.
        let mut tail = vec![row(3)];
        attach(&messages, &mut tail);
        assert_eq!(tail[0].response_stats, rows[0].response_stats);
    }

    #[test]
    fn response_stats_require_each_stored_prompt_and_receipt_and_check_overflow() {
        let round = |prompt_tokens, metered_cost_nanos| {
            let usage = StoredTokenUsage {
                prompt_tokens,
                metered_cost_nanos,
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
                ..usage(0).unwrap()
            };
            text(Role::Assistant, "answer", Some(usage))
        };
        let totals = |a, b| {
            let mut rows = [row(1)];
            attach(&[a, b], &mut rows);
            let stats = rows[0].response_stats.as_ref().unwrap();
            (stats.prompt_tokens, stats.metered_cost_nanos)
        };
        let zero = Some(0);
        let one = Some(1);
        let max = Some(u64::MAX);
        assert_eq!(totals(round(zero, zero), round(zero, zero)), (zero, zero));
        for missing_or_overflow in [None, max] {
            assert_eq!(
                totals(round(one, one), round(missing_or_overflow, zero)),
                (None, one)
            );
            assert_eq!(
                totals(round(one, one), round(zero, missing_or_overflow)),
                (one, None)
            );
        }
    }

    #[test]
    fn jarvis_user_starts_a_separate_historical_turn() {
        let mut messages = vec![
            text(Role::User, "typed", None),
            text(Role::Assistant, "first", usage(10)),
            text(Role::User, "voice", None),
            text(Role::Assistant, "second", usage(20)),
        ];
        messages[2].display_role = Some(jcode_session_types::StoredDisplayRole::JarvisUser);
        assert!(super::super::stored_message_is_user_turn(&messages[2]));
        let mut rows = vec![row(1), row(3)];
        attach(&messages, &mut rows);
        assert_eq!(
            rows[0].response_stats.as_ref().unwrap().input_tokens,
            Some(10)
        );
        assert_eq!(
            rows[1].response_stats.as_ref().unwrap().input_tokens,
            Some(20)
        );
    }

    #[test]
    fn response_stats_unknown_cache_and_old_usage_are_not_zero() {
        let mut messages = vec![
            text(Role::Assistant, "round", usage(10)),
            text(Role::Assistant, "answer", usage(20)),
        ];
        messages[0]
            .token_usage
            .as_mut()
            .unwrap()
            .cache_read_input_tokens = None;
        let mut rows = vec![row(0), row(1)];
        attach(&messages, &mut rows);
        assert!(rows[0].response_stats.is_none());
        assert_eq!(
            rows[1].response_stats.as_ref().unwrap().cache_read_tokens,
            None
        );
        assert_eq!(
            rows[1].response_stats.as_ref().unwrap().input_tokens,
            Some(30)
        );
        messages[0].token_usage = None;
        let mut rows = vec![row(1)];
        attach(&messages, &mut rows);
        assert!(rows[0].response_stats.is_none());
    }

    #[test]
    fn partial_assistant_usage_hides_placeholders_but_keeps_reported_cache() {
        let mut messages = vec![
            text(Role::Assistant, "round", usage(10)),
            text(Role::Assistant, "answer", usage(0)),
        ];
        for message in &mut messages {
            let usage = message.token_usage.as_mut().unwrap();
            usage.prompt_tokens = Some(10);
            usage.metered_cost_nanos = Some(0);
        }
        messages[1].token_usage.as_mut().unwrap().partial = true;
        let mut rows = vec![row(1)];
        attach(&messages, &mut rows);
        let stats = rows[0].response_stats.as_ref().unwrap();
        assert_eq!(stats.input_tokens, None);
        assert_eq!(stats.output_tokens, None);
        assert_eq!(stats.prompt_tokens, None);
        assert_eq!(stats.metered_cost_nanos, None);
        assert_eq!(stats.cache_read_tokens, Some(6));
        assert_eq!(stats.cache_creation_tokens, Some(8));
    }

    #[test]
    fn response_only_usage_hides_even_cache_stats_for_its_restored_turn() {
        let mut mirrored = usage(10).unwrap();
        mirrored.response_only = true;
        mirrored.prompt_tokens = Some(17);
        mirrored.metered_cost_nanos = Some(0);
        let messages = vec![
            text(Role::User, "remote", None),
            text(Role::Assistant, "last response", Some(mirrored.clone())),
            text(Role::User, "mixed", None),
            text(Role::Assistant, "remote round", Some(mirrored)),
            text(Role::Assistant, "local round", usage(20)),
            text(Role::User, "local", None),
            text(Role::Assistant, "answer", usage(30)),
        ];
        let mut session = super::super::Session::create(None, None);
        session.messages = serde_json::from_value(serde_json::to_value(messages).unwrap()).unwrap();
        let rows = super::super::render_messages(&session);
        let stats: Vec<_> = rows
            .iter()
            .filter_map(|row| row.response_stats.as_ref())
            .collect();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].input_tokens, Some(30));
    }

    #[test]
    fn response_stats_pending_tool_call_has_no_footer() {
        let mut messages = vec![
            text(Role::Assistant, "working", usage(10)),
            text(Role::Assistant, "", usage(20)),
        ];
        tool_call(&mut messages[1]);
        let mut rows = vec![row(0)];
        attach(&messages, &mut rows);
        assert!(rows[0].response_stats.is_none());
    }
    #[test]
    fn response_stats_survive_stored_json_and_real_rendering() {
        let receipt = "Swarm wait 1b182cd1-cb68-4341-9b3f-7ec3744add06 satisfied";
        let messages = vec![
            text(Role::User, "prompt", None),
            text(Role::Assistant, "first", usage(10)),
            text(Role::User, receipt, None),
            text(Role::Assistant, "final", usage(20)),
        ];
        let encoded = serde_json::to_string(&messages).unwrap();
        let mut session = super::super::Session::create(None, None);
        session.messages = serde_json::from_str(&encoded).unwrap();
        let rows = super::super::render_messages(&session);
        assert_eq!(rows.len(), 4);
        assert!(rows[0].response_stats.is_none());
        assert!(rows[1].response_stats.is_none());
        assert_eq!(rows[2].role, "background_task");
        assert_eq!(rows[2].content, receipt);
        assert!(!super::super::stored_message_is_user_turn(
            &session.messages[2]
        ));
        let wire = serde_json::to_value(&rows[3]).unwrap();
        assert_eq!(wire["response_stats"]["input_tokens"], 30);
        assert!(wire["response_stats"].get("duration_secs").is_none());
    }
    #[test]
    fn response_stats_internal_rows_do_not_split_and_overflow_is_unknown() {
        let mut internal = text(Role::User, "internal continuation", None);
        internal.display_role = Some(jcode_session_types::StoredDisplayRole::System);
        let messages = vec![
            text(Role::Assistant, "first", usage(u64::MAX)),
            internal,
            text(Role::Assistant, "final", usage(1)),
        ];
        let mut rows = vec![row(0), row(2)];
        attach(&messages, &mut rows);
        assert!(rows[0].response_stats.is_none());
        let stats = rows[1].response_stats.as_ref().unwrap();
        assert_eq!(stats.input_tokens, None);
        assert_eq!(stats.output_tokens, Some(4));
    }
}
