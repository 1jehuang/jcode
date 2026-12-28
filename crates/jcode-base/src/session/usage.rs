//! Request-local facts persist across changes of provider, account and price.
use super::{Role, Session, StoredTokenUsage};
use crate::protocol::{TokenUsageTotals, UsagePricingStatus};
use jcode_provider_core::SimpleCompletionUsage;
use std::time::Duration;

/// Both agent loops and the inline client store only provider-reported counters.
/// The caller resolves the prompt with the transport's cache convention now,
/// while that identity is still available. A last-response mirror keeps its
/// own counters and receipt without claiming coverage of the remote turn.
pub fn stored_token_usage(
    counters: &SimpleCompletionUsage,
    prompt_tokens: Option<u64>,
    elapsed: Duration,
    pricing: Option<UsagePricingStatus>,
    response_only: bool,
) -> Option<StoredTokenUsage> {
    if counters.is_empty() {
        return None;
    }
    let partial = counters.input_tokens.is_none()
        || counters.output_tokens.is_none()
        || pricing == Some(UsagePricingStatus::Partial);
    Some(StoredTokenUsage {
        prompt_tokens: counters.input_tokens.and(prompt_tokens),
        input_tokens: counters.input_tokens.unwrap_or(0),
        output_tokens: counters.output_tokens.unwrap_or(0),
        cache_read_input_tokens: counters.cache_read_input_tokens,
        cache_creation_input_tokens: counters.cache_creation_input_tokens,
        // A mirror's elapsed time covers the remote loop, not this response.
        // Omit an unrepresentable duration rather than truncating it.
        request_elapsed_ms: match u64::try_from(elapsed.as_millis()) {
            Ok(ms) if !response_only => Some(ms),
            _ => None,
        },
        partial,
        response_only,
        unpriced: !partial && pricing == Some(UsagePricingStatus::Unpriced),
        metered_cost_nanos: match pricing {
            Some(UsagePricingStatus::Metered { nanos }) if !partial => Some(nanos),
            _ => None,
        },
    })
}

impl Session {
    /// An accepted call can have no storable content. Record only the gap,
    /// without creating an assistant message or changing another call's receipt.
    pub fn record_omitted_response(&mut self) -> anyhow::Result<()> {
        if let Some(last) = self.messages.last()
            && self.omitted_response_after.insert(last.id.clone())
        {
            self.save()?;
        }
        Ok(())
    }

    pub fn has_omitted_response_after(&self, message_id: &str) -> bool {
        self.omitted_response_after.contains(message_id)
    }

    /// The first response after `message_count` may have left no new row, so
    /// include the preceding prompt. Ignore removed anchors until rewind undo.
    pub fn has_omitted_response_since(&self, message_count: usize) -> bool {
        !self.omitted_response_after.is_empty()
            && self
                .messages
                .iter()
                .skip(message_count.saturating_sub(1))
                .any(|m| self.has_omitted_response_after(&m.id))
    }

    pub fn token_usage_totals(&self) -> TokenUsageTotals {
        let mut totals = TokenUsageTotals {
            cache_prompt_tokens: Some(0),
            partial: self.has_omitted_response_since(0),
            ..Default::default()
        };
        let mut cost = Some(0u64);
        for message in self.messages.iter().filter(|m| m.role == Role::Assistant) {
            let Some(usage) = message.token_usage.as_ref() else {
                totals.partial = true;
                continue;
            };
            totals.messages_with_token_usage += 1;
            totals.partial |= usage.partial || usage.response_only;
            cost = cost
                .zip(usage.response_cost_nanos())
                .and_then(|(a, b)| a.checked_add(b));
            // Retain the observed counters for diagnostics even when the whole
            // session cannot be reported as a complete total.
            let mut add = |sum: &mut u64, n| {
                *sum = sum.checked_add(n).unwrap_or_else(|| {
                    totals.partial = true;
                    u64::MAX
                });
            };
            add(&mut totals.input_tokens, usage.input_tokens);
            add(&mut totals.output_tokens, usage.output_tokens);
            if usage.cache_read_input_tokens.is_some()
                || usage.cache_creation_input_tokens.is_some()
            {
                totals.cache_prompt_tokens = totals
                    .cache_prompt_tokens
                    .zip(usage.prompt_tokens)
                    .and_then(|(a, b)| a.checked_add(b));
                add(&mut totals.cache_reported_input_tokens, usage.input_tokens);
            }
            add(
                &mut totals.cache_read_input_tokens,
                usage.cache_read_input_tokens.unwrap_or(0),
            );
            add(
                &mut totals.cache_creation_input_tokens,
                usage.cache_creation_input_tokens.unwrap_or(0),
            );
        }
        if !totals.partial && totals.messages_with_token_usage > 0 {
            totals.metered_cost_nanos = cost;
        }
        totals
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_usage_cost_and_partial_survive_json_without_changing_legacy_shape() {
        let original = serde_json::json!({"input_tokens": 12, "output_tokens": 0});
        let mut usage: StoredTokenUsage = serde_json::from_value(original.clone()).unwrap();
        assert!(!usage.response_only && !usage.unpriced);
        assert_eq!(serde_json::to_value(&usage).unwrap(), original);
        for response_only in [false, true] {
            usage.response_only = response_only;
            for (partial, unpriced, nanos) in [
                (true, false, None),
                (true, false, Some(1)),
                (false, true, None),
                (false, true, Some(0)),
                (false, false, None),
                (false, false, Some(0)),
                (false, false, Some(123_456_789)),
                (false, false, Some(u64::MAX)),
            ] {
                usage.partial = partial;
                usage.unpriced = unpriced;
                usage.metered_cost_nanos = nanos;
                let restored: StoredTokenUsage =
                    serde_json::from_value(serde_json::to_value(&usage).unwrap()).unwrap();
                assert_eq!(restored.partial, partial);
                assert_eq!(restored.unpriced, unpriced);
                assert_eq!(
                    restored.response_cost_nanos(),
                    nanos.filter(|_| !partial && !unpriced)
                );
                assert_eq!(restored.response_only, response_only);
                assert_eq!(restored.metered_cost_nanos, nanos);
            }
        }
    }

    fn usage(input: u64, nanos: u64) -> StoredTokenUsage {
        stored_token_usage(
            &SimpleCompletionUsage {
                input_tokens: Some(input),
                output_tokens: Some(0),
                ..Default::default()
            },
            Some(input),
            Duration::ZERO,
            Some(UsagePricingStatus::Metered { nanos }),
            false,
        )
        .unwrap()
    }

    #[test]
    fn elapsed_overflow_omits_only_the_duration() {
        let counters = SimpleCompletionUsage {
            input_tokens: Some(12),
            output_tokens: Some(3),
            ..Default::default()
        };
        for (elapsed, expected) in [
            (Duration::from_millis(u64::MAX), Some(u64::MAX)),
            (Duration::MAX, None),
        ] {
            let stored = stored_token_usage(&counters, Some(12), elapsed, None, false).unwrap();
            assert_eq!(stored.request_elapsed_ms, expected);
            assert_eq!(stored.prompt_tokens, Some(12));
            assert!(!stored.partial);
        }
    }

    #[test]
    fn response_only_receipts_keep_observed_counts_but_not_complete_session_totals() {
        let store = |counters: &SimpleCompletionUsage, nanos| {
            stored_token_usage(
                counters,
                Some(12),
                Duration::ZERO,
                Some(UsagePricingStatus::Metered { nanos }),
                true,
            )
        };
        let mut counters = SimpleCompletionUsage::default();
        assert!(store(&counters, 0).is_none());
        counters.observe(Some(10), None, Some(2), Some(0));
        let partial = store(&counters, 0).unwrap();
        assert!(partial.response_only && partial.partial);
        assert_eq!(partial.metered_cost_nanos, None);

        counters.observe(None, Some(0), None, None);
        for nanos in [0, 123] {
            let mirrored = store(&counters, nanos).unwrap();
            assert!(mirrored.response_only && !mirrored.partial);
            assert_eq!(mirrored.request_elapsed_ms, None);
            assert_eq!(mirrored.metered_cost_nanos, Some(nanos));
            let mut session = Session::create_with_id("mirrored_receipt".into(), None, None);
            session.add_message_ext(Role::Assistant, vec![], None, Some(mirrored));
            session.add_message_ext(Role::Assistant, vec![], None, Some(usage(3, 1)));
            let totals = session.token_usage_totals();
            assert!(totals.partial);
            assert_eq!(totals.messages_with_token_usage, 2);
            assert_eq!(totals.input_tokens, 13);
            assert_eq!(totals.cache_read_input_tokens, 2);
            assert_eq!(totals.cache_prompt_tokens, Some(12));
            assert_eq!(totals.prompt_tokens(), None);
            assert_eq!(totals.metered_cost_nanos, None);
        }
    }

    #[test]
    fn token_usage_totals_require_complete_assistant_coverage() {
        let mut session = Session::create_with_id("receipt_rows".into(), None, None);
        session.add_message_ext(Role::User, vec![], None, Some(usage(50, 123)));
        let empty = session.token_usage_totals();
        assert!(!empty.has_history());
        assert_eq!(empty.metered_cost_nanos, None);
        session.add_message_ext(Role::Assistant, vec![], None, Some(usage(0, 0)));
        let zero = session.token_usage_totals();
        assert_eq!(zero.prompt_tokens(), Some(0));
        assert_eq!(zero.complete_cost_nanos(), Some(0));
        let mut split = usage(3, 111);
        split.cache_read_input_tokens = Some(8);
        split.prompt_tokens = Some(11);
        session.add_message_ext(Role::Assistant, vec![], None, Some(split));
        session.add_message_ext(Role::Assistant, vec![], None, Some(usage(20, 222)));
        let complete = session.token_usage_totals();
        assert_eq!(complete.input_tokens, 23);
        assert_eq!(complete.prompt_tokens(), Some(31));
        assert_eq!(complete.complete_cost_nanos(), Some(333));
        session.add_message(Role::Assistant, vec![]);
        let missing = session.token_usage_totals();
        assert!(missing.partial);
        assert_eq!(missing.messages_with_token_usage, 3);
        assert_eq!(missing.metered_cost_nanos, None);
        assert_eq!(missing.prompt_tokens(), None);
    }

    #[test]
    fn token_usage_totals_dont_invent_zero_or_wrap_unknowns() {
        for (partial, nanos) in [(true, Some(100)), (false, None), (false, Some(u64::MAX))] {
            let mut session = Session::create_with_id("incomplete_receipts".into(), None, None);
            session.add_message_ext(Role::Assistant, vec![], None, Some(usage(10, 1)));
            let mut row = usage(20, 0);
            row.partial = partial;
            row.metered_cost_nanos = nanos;
            session.add_message_ext(Role::Assistant, vec![], None, Some(row));
            let totals = session.token_usage_totals();
            assert_eq!(totals.partial, partial);
            assert_eq!(totals.metered_cost_nanos, None);
            assert_eq!(totals.prompt_tokens(), (!partial).then_some(30));
        }
        let mut session = Session::create_with_id("missing_usage".into(), None, None);
        session.add_message(Role::Assistant, vec![]);
        let absent = session.token_usage_totals();
        assert!(absent.has_history() && absent.partial);
        assert_eq!(absent.messages_with_token_usage, 0);
        assert_eq!(absent.metered_cost_nanos, None);
    }
}
