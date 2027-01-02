use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TurnTokenUsage {
    pub(super) prompt_tokens: Option<u64>,
    pub(super) input_tokens: u64,
    pub(super) output_tokens: u64,
    pub(super) cache_read_input_tokens: Option<u64>,
    pub(super) cache_creation_input_tokens: Option<u64>,
}

pub(super) fn turn_token_usage_after(
    messages: &[crate::session::StoredMessage],
    start_message_index: usize,
) -> Option<TurnTokenUsage> {
    let mut usage = TurnTokenUsage {
        prompt_tokens: Some(0),
        input_tokens: 0,
        output_tokens: 0,
        cache_read_input_tokens: Some(0),
        cache_creation_input_tokens: Some(0),
    };
    let mut saw_usage = false;

    for message in messages.iter().skip(start_message_index) {
        if !matches!(&message.role, Role::Assistant) {
            continue;
        }
        // The hook has no coverage field. A missing, partial or last-response
        // round makes the required totals unknown, even if others reported usage.
        let message_usage = message
            .token_usage
            .as_ref()
            .filter(|u| !u.partial && !u.response_only)?;

        saw_usage = true;
        let add = |acc: Option<u64>, v: Option<u64>| acc?.checked_add(v?);
        usage.prompt_tokens = add(usage.prompt_tokens, message_usage.prompt_tokens);
        usage.input_tokens = usage.input_tokens.checked_add(message_usage.input_tokens)?;
        usage.output_tokens = usage
            .output_tokens
            .checked_add(message_usage.output_tokens)?;
        usage.cache_read_input_tokens = add(
            usage.cache_read_input_tokens,
            message_usage.cache_read_input_tokens,
        );
        usage.cache_creation_input_tokens = add(
            usage.cache_creation_input_tokens,
            message_usage.cache_creation_input_tokens,
        );
    }

    saw_usage.then_some(usage)
}
