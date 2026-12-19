use super::*;

#[cfg(feature = "aws-sdk")]
pub(super) fn bedrock_token_usage(
    usage: &aws_sdk_bedrockruntime::types::TokenUsage,
) -> StreamEvent {
    // Bedrock input is disjoint from the cache counters. Leave normalization
    // to the usage-report boundary, rather than folding cache tokens in here.
    StreamEvent::TokenUsage {
        input_tokens: u64::try_from(usage.input_tokens()).ok(),
        output_tokens: u64::try_from(usage.output_tokens()).ok(),
        cache_read_input_tokens: usage
            .cache_read_input_tokens()
            .and_then(|v| u64::try_from(v).ok()),
        cache_creation_input_tokens: usage
            .cache_write_input_tokens()
            .and_then(|v| u64::try_from(v).ok()),
    }
}

/// Supplied by the application, which owns the credential ledger and pricing
/// cache. Keep the SDK adapter independent of both, including on provider forks.
pub type UsageRecorder = fn(
    String,
    jcode_provider_core::SimpleCompletionUsage,
) -> futures::future::BoxFuture<'static, ()>;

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
        record(model, report).await;
    }
    if let Some(usage) = usage {
        let _ = tx.send(Ok(usage)).await;
    }
    if stop_reason.is_some() {
        let _ = tx.send(Ok(StreamEvent::MessageEnd { stop_reason })).await;
    }
}

impl BedrockProvider {
    pub fn with_usage_recorder(mut self, recorder: UsageRecorder) -> Self {
        self.usage_recorder = Some(recorder);
        self
    }
}
