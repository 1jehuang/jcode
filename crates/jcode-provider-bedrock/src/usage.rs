use super::*;

#[cfg(feature = "aws-sdk")]
pub(super) fn bedrock_token_usage(
    usage: &aws_sdk_bedrockruntime::types::TokenUsage,
) -> StreamEvent {
    // Bedrock input is disjoint from the cache counters. Leave normalization
    // to the usage-report boundary, rather than folding cache tokens in here.
    let count = |n: i32| (n >= 0).then_some(n as u64);
    StreamEvent::TokenUsage {
        input_tokens: count(usage.input_tokens()),
        output_tokens: count(usage.output_tokens()),
        cache_read_input_tokens: usage.cache_read_input_tokens().and_then(count),
        cache_creation_input_tokens: usage.cache_write_input_tokens().and_then(count),
    }
}

/// Supplied by the application, which owns the credential ledger and pricing
/// cache. Keep the SDK adapter independent of both, including on provider forks.
pub type UsageRecorder =
    fn(
        String,
        jcode_provider_core::SimpleCompletionUsage,
    ) -> futures::future::BoxFuture<'static, Option<jcode_message_types::StreamEvent>>;

#[cfg(feature = "aws-sdk")]
pub(super) async fn finish_response(
    tx: &mpsc::Sender<Result<StreamEvent>>,
    recorder: Option<UsageRecorder>,
    model: String,
    usage: Option<StreamEvent>,
    stop_reason: Option<String>,
) {
    if let Some(record) = recorder
        && (usage.is_some() || stop_reason.is_some())
    {
        let mut report = jcode_provider_core::SimpleCompletionUsage::default();
        if let Some(StreamEvent::TokenUsage {
            input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
        }) = &usage
        {
            report.observe(
                *input_tokens,
                *output_tokens,
                *cache_read_input_tokens,
                *cache_creation_input_tokens,
            );
        }
        if let Some(receipt) = record(model, report).await
            && tx.send(Ok(receipt)).await.is_err()
        {
            return;
        }
    }
    if let Some(usage) = usage
        && tx.send(Ok(usage)).await.is_err()
    {
        return;
    }
    if stop_reason.is_some()
        && tx
            .send(Ok(StreamEvent::MessageEnd { stop_reason }))
            .await
            .is_err()
    {
        jcode_logging::debug("Bedrock consumer closed after terminal usage");
    }
}

impl BedrockProvider {
    pub fn with_usage_recorder(mut self, recorder: UsageRecorder) -> Self {
        self.usage_recorder = Some(recorder);
        self
    }
}
