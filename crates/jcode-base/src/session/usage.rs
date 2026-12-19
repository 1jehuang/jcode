//! Request-local facts persist across changes of provider, account and price.
use super::{Role, Session, StoredTokenUsage};
use crate::protocol::{TokenUsageTotals, UsagePricingStatus};
use jcode_provider_core::SimpleCompletionUsage;
use std::time::Duration;

/// Both agent loops and the inline client store only provider-reported counters.
/// The caller resolves the prompt with the transport's cache convention now,
/// while that identity is still available.
pub fn stored_token_usage(
    counters: &SimpleCompletionUsage,
    prompt_tokens: Option<u64>,
    elapsed: Duration,
    pricing: Option<UsagePricingStatus>,
) -> Option<StoredTokenUsage> {
    if counters.is_empty() {
        return None;
    }
    let partial = counters.input_tokens.is_none()
        || counters.output_tokens.is_none()
        || pricing == Some(UsagePricingStatus::Partial);
    let elapsed_ms = elapsed.as_millis();
    Some(StoredTokenUsage {
        prompt_tokens: counters.input_tokens.and(prompt_tokens),
        input_tokens: counters.input_tokens.unwrap_or(0),
        output_tokens: counters.output_tokens.unwrap_or(0),
        cache_read_input_tokens: counters.cache_read_input_tokens,
        cache_creation_input_tokens: counters.cache_creation_input_tokens,
        request_elapsed_ms: (elapsed_ms <= u128::from(u64::MAX)).then_some(elapsed_ms as u64),
        partial,
        metered_cost_nanos: match pricing {
            Some(UsagePricingStatus::Metered { nanos }) if !partial => Some(nanos),
            _ => None,
        },
    })
}

impl Session {
    pub fn token_usage_totals(&self) -> TokenUsageTotals {
        let mut totals = TokenUsageTotals {
            cache_prompt_tokens: Some(0),
            ..Default::default()
        };
        let mut cost = Some(0u64);
        for message in self.messages.iter().filter(|m| m.role == Role::Assistant) {
            let Some(usage) = message.token_usage.as_ref() else {
                totals.partial = true;
                continue;
            };
            totals.messages_with_token_usage += 1;
            totals.partial |= usage.partial;
            cost = cost
                .zip(usage.metered_cost_nanos)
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
        )
        .unwrap()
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
