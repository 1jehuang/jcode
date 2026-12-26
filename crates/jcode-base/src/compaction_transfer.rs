use super::*;

pub async fn build_transfer_compaction_state(
    provider: Arc<dyn Provider>,
    messages: Vec<Message>,
    existing_state: Option<crate::session::StoredCompactionState>,
) -> Result<Option<crate::session::StoredCompactionState>> {
    let existing_summary = existing_state.as_ref().map(|state| Summary {
        text: state.summary_text.clone(),
        openai_encrypted_content: state.openai_encrypted_content.clone(),
        covers_up_to_turn: state.covers_up_to_turn,
        original_turn_count: state.original_turn_count,
    });

    if messages.is_empty() {
        return Ok(existing_state.map(|mut state| {
            state.compacted_count = 0;
            state
        }));
    }

    let prior_turns = existing_state
        .as_ref()
        .map(|state| state.original_turn_count.max(state.covers_up_to_turn))
        .unwrap_or(0);
    let total_turns = prior_turns + messages.len();
    // The new session gets only the summary, so it has to represent every message.
    let mut summary = existing_summary;
    let mut rest = messages;
    let result = loop {
        let result =
            generate_compaction_artifact(provider.clone(), rest.clone(), summary.take()).await?;
        if result.summarized_messages >= rest.len() {
            break result;
        }
        rest.drain(..result.summarized_messages);
        summary = Some(Summary {
            text: result.summary_text,
            openai_encrypted_content: result.openai_encrypted_content.map(Into::into),
            covers_up_to_turn: total_turns - rest.len(),
            original_turn_count: total_turns - rest.len(),
        });
    };

    Ok(Some(crate::session::StoredCompactionState {
        summary_text: result.summary_text,
        openai_encrypted_content: result.openai_encrypted_content.map(Into::into),
        covers_up_to_turn: total_turns,
        original_turn_count: total_turns,
        compacted_count: 0,
    }))
}
