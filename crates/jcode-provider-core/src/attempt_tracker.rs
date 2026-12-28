//! Per-attempt stream output tracking for provider retry loops.
//!
//! Retry loops re-invoke a provider's `stream_response` with the same event
//! sender after a transient transport fault (e.g. TLS `BadRecordMac`, idle
//! timeout, connection reset). If the failed attempt already streamed output
//! to the consumer, blindly replaying the request duplicates that output.
//!
//! [`track_attempt_output`] wraps the outer sender for the duration of one
//! attempt and records whether any *replay-visible* event passed through. On a
//! retryable failure the loop can then emit [`StreamEvent::RetryRollback`] so
//! consumers discard the partial output before the replay streams in.
//!
//! Tool drafts are not executed until the agent receives a complete response.
//! Generated files, native actions, and tool receipts are different: replay is
//! unsafe once any of those has escaped the provider.

use anyhow::Result;
use jcode_message_types::StreamEvent;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Whether an event renders as content on the consumer side, such that
/// replaying the request after it was emitted would visibly duplicate output.
///
/// Transient connection labels can be overwritten safely. Usage snapshots,
/// prices, and response attributes instead accumulate within an attempt.
fn stream_event_is_replay_visible(event: &StreamEvent) -> bool {
    match event {
        StreamEvent::TextDelta(_)
        | StreamEvent::TextSuffixReplace { .. }
        | StreamEvent::TextDone
        | StreamEvent::ToolUseStart { .. }
        | StreamEvent::ToolInputDelta(_)
        | StreamEvent::ToolInputDeltaFor { .. }
        | StreamEvent::ToolUseEndFor { .. }
        | StreamEvent::ToolUseSignatureFor { .. }
        | StreamEvent::ToolUseEnd
        | StreamEvent::ToolUseSignature(_)
        | StreamEvent::ToolResult { .. }
        | StreamEvent::SoftInterruptRelayed { .. }
        | StreamEvent::GeneratedImage { .. }
        | StreamEvent::ThinkingDelta(_)
        | StreamEvent::ThinkingSignatureDelta(_)
        | StreamEvent::OpenAIReasoning { .. }
        | StreamEvent::MessageEnd { .. }
        | StreamEvent::Compaction { .. }
        | StreamEvent::NativeToolCall { .. }
        | StreamEvent::ProviderNative { .. }
        // Attribution must be rolled back even if no text arrived, otherwise
        // an attempt lacking model metadata can inherit the failed model ID.
        | StreamEvent::ResolvedModel { .. }
        | StreamEvent::TokenUsage { .. }
        | StreamEvent::MeteredCost(_)
        | StreamEvent::CacheWriteTtls(_)
        | StreamEvent::ServiceTier { .. } => true,
        StreamEvent::ThinkingStart
        | StreamEvent::ThinkingEnd
        | StreamEvent::ThinkingDone { .. }
        | StreamEvent::RetryRollback { .. }
        | StreamEvent::CacheObservation(_)
        | StreamEvent::InputIncludesCache(_)
        | StreamEvent::ConnectionType { .. }
        | StreamEvent::ConnectionPhase { .. }
        | StreamEvent::StatusDetail { .. }
        | StreamEvent::ServingAccount { .. }
        | StreamEvent::ServingRoute { .. }
        | StreamEvent::Error { .. }
        | StreamEvent::SessionId(_)
        | StreamEvent::UpstreamProvider { .. } => false,
    }
}

/// Provider searches, clock observations and message phases are read-only.
/// Roll them back with draft text. Unknown native actions fail closed.
pub fn stream_event_commits_work(event: &StreamEvent) -> bool {
    match event {
        StreamEvent::GeneratedImage { .. }
        | StreamEvent::NativeToolCall { .. }
        | StreamEvent::ToolResult { .. } => true,
        StreamEvent::ProviderNative { provider, item } => {
            use jcode_message_types::provider_native::{
                OPENAI_MESSAGE_PHASE, is_openai_timing_item,
            };
            match (provider.as_str(), item["type"].as_str()) {
                ("openai", _) if is_openai_timing_item(item) => false,
                ("openai", Some("web_search_call" | OPENAI_MESSAGE_PHASE))
                | ("anthropic", Some("web_search_tool_result")) => false,
                ("anthropic", Some("server_tool_use")) => item["name"] != "web_search",
                _ => true,
            }
        }
        _ => false,
    }
}

#[derive(Default)]
struct AttemptReport {
    visible: bool,
    committed: bool,
    forwarded_error: bool,
}

/// Dropping the guard aborts the attempt's forwarder. A single task owns the
/// report, so waiting for it also orders all events before any retry decision.
pub struct AttemptGuard {
    forwarder: JoinHandle<AttemptReport>,
}

impl AttemptGuard {
    async fn drain(mut self) -> Result<AttemptReport, tokio::task::JoinError> {
        (&mut self.forwarder).await
    }

    /// Drain a successful attempt. Use [`Self::finish_checked`] on any path that can replay.
    pub async fn finish(self) -> bool {
        match self.drain().await {
            Ok(report) => report.visible,
            Err(error) => {
                jcode_logging::warn(&format!("Provider event forwarding failed: {error}"));
                false
            }
        }
    }

    /// Drain before *any* retry or transport/model fallback. None means stop:
    /// the consumer left, it already got the failure, or we reported a terminal
    /// error here. Some(true) means the draft needs a rollback before replay.
    pub async fn finish_checked(
        self,
        outer: &mpsc::Sender<Result<StreamEvent>>,
        failure: Option<&str>,
    ) -> Option<bool> {
        use crate::recovery::{INFERENCE_NO_REPLAY, turn_stop};
        let terminal = match self.drain().await {
            Err(_) => anyhow::anyhow!("{INFERENCE_NO_REPLAY}: provider event forwarding failed"),
            Ok(report) => {
                if outer.is_closed() || report.forwarded_error {
                    return None;
                }
                match failure {
                    Some(message) if turn_stop(message).is_some() => {
                        anyhow::Error::msg(message.to_owned())
                    }
                    Some(message) if report.committed => {
                        anyhow::anyhow!("{INFERENCE_NO_REPLAY}: {message}")
                    }
                    _ => return Some(report.visible),
                }
            }
        };
        if outer.send(Err(terminal)).await.is_err() {
            jcode_logging::debug("Provider consumer closed before terminal delivery");
        }
        None
    }
}

impl Drop for AttemptGuard {
    fn drop(&mut self) {
        self.forwarder.abort();
    }
}

/// Wrap `outer` for a single retry attempt. Returns a sender to pass into the
/// attempt's `stream_response` call and a guard that reports whether the
/// attempt emitted replay-visible output.
///
/// All events are forwarded in order to `outer`. The forwarder ends when the
/// attempt sender (and all its clones) are dropped, so callers must drop the
/// returned sender (usually implicit: `stream_response` consumes it) before
/// awaiting the guard.
pub fn track_attempt_output(
    outer: mpsc::Sender<Result<StreamEvent>>,
) -> (mpsc::Sender<Result<StreamEvent>>, AttemptGuard) {
    let (attempt_tx, mut attempt_rx) = mpsc::channel::<Result<StreamEvent>>(32);
    let forwarder = tokio::spawn(async move {
        let mut report = AttemptReport::default();
        loop {
            let item = tokio::select! {
                biased;
                _ = outer.closed() => break,
                item = attempt_rx.recv() => match item {
                    Some(item) => item,
                    None => break,
                },
            };
            match &item {
                Err(_) | Ok(StreamEvent::Error { .. }) => report.forwarded_error = true,
                Ok(event) => {
                    report.visible |= stream_event_is_replay_visible(event);
                    report.committed |= stream_event_commits_work(event)
                        || matches!(
                            event,
                            StreamEvent::MessageEnd { .. }
                                | StreamEvent::SoftInterruptRelayed { .. }
                        );
                }
            }
            if outer.send(item).await.is_err() {
                // Consumer hung up; closing the attempt channel lets the
                // in-flight attempt observe `tx.closed()` / send errors.
                break;
            }
        }
        report
    });
    (attempt_tx, AttemptGuard { forwarder })
}

/// Only race cancellable work against consumer closure. A credential rotation
/// already in flight must finish persistence before entering this boundary.
pub async fn while_consumer_open<T>(
    outer: &mpsc::Sender<Result<StreamEvent>>,
    operation: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        _ = outer.closed() => None,
        result = operation => Some(result),
    }
}

/// Backoff belongs to the request. Stop must not leave a sleeping retry
/// task that opens a new connection after its consumer has gone away.
pub async fn wait_to_retry(
    outer: &mpsc::Sender<Result<StreamEvent>>,
    delay: std::time::Duration,
) -> bool {
    while_consumer_open(outer, tokio::time::sleep(delay))
        .await
        .is_some()
        && !outer.is_closed()
}

/// Exponential backoff with +/-20% jitter for provider retry loops.
///
/// Pure exponential backoff retries every in-flight session in lockstep during
/// a correlated upstream outage (thundering herd). Jitter spreads the retries
/// out. `attempt` is the 0-based index of the attempt about to run (so the
/// first retry, `attempt == 1`, waits ~`base_ms`).
pub fn retry_backoff_delay(attempt: u32, base_ms: u64) -> std::time::Duration {
    use rand::Rng;
    let exp = base_ms.saturating_mul(1u64 << attempt.saturating_sub(1).min(16));
    let jittered = (exp as f64 * rand::rng().random_range(0.8..1.2)) as u64;
    std::time::Duration::from_millis(jittered.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn queued_effects_stop_replay_after_forwarding_in_order() {
        for event in [
            StreamEvent::GeneratedImage {
                id: "image".into(),
                path: "test".into(),
                metadata_path: None,
                output_format: "png".into(),
                revised_prompt: None,
            },
            StreamEvent::NativeToolCall {
                request_id: "n".into(),
                tool_name: "write".into(),
                input: serde_json::json!({}),
            },
            StreamEvent::ToolResult {
                tool_use_id: "x".into(),
                content: "already ran".into(),
                is_error: true,
            },
            StreamEvent::ProviderNative {
                provider: "new".into(),
                item: serde_json::json!({"type":"action"}),
            },
            StreamEvent::MessageEnd { stop_reason: None },
        ] {
            let (outer, mut rx) = mpsc::channel(4);
            let (attempt, guard) = track_attempt_output(outer.clone());
            attempt.send(Ok(event)).await.unwrap();
            drop(attempt);
            assert_eq!(
                guard
                    .finish_checked(&outer, Some("503 connection reset"))
                    .await,
                None
            );
            assert!(rx.recv().await.unwrap().is_ok());
            let error = rx.recv().await.unwrap().unwrap_err();
            assert_eq!(
                crate::recovery::turn_stop(&error.to_string()),
                Some(crate::recovery::TurnStop::CommittedWork)
            );
            assert!(rx.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn draft_and_search_output_can_rollback_but_terminal_delivery_cannot() {
        let (outer, mut rx) = mpsc::channel(12);
        for event in [
            StreamEvent::TextDelta("draft".into()),
            StreamEvent::ToolUseStart {
                id: "unexecuted".into(),
                name: "write".into(),
            },
            StreamEvent::ProviderNative {
                provider: "openai".into(),
                item: serde_json::json!({"type":"web_search_call"}),
            },
            StreamEvent::ProviderNative {
                provider: "anthropic".into(),
                item: serde_json::json!({"type":"server_tool_use","name":"web_search"}),
            },
        ] {
            let (attempt, guard) = track_attempt_output(outer.clone());
            attempt.send(Ok(event)).await.unwrap();
            drop(attempt);
            assert_eq!(
                guard.finish_checked(&outer, Some("connection reset")).await,
                Some(true)
            );
            assert!(rx.recv().await.unwrap().is_ok());
        }
        let (attempt, guard) = track_attempt_output(outer.clone());
        attempt
            .send(Ok(StreamEvent::Error {
                message: "already sent".into(),
                retry_after_secs: None,
            }))
            .await
            .unwrap();
        drop(attempt);
        assert_eq!(
            guard.finish_checked(&outer, Some("stream error")).await,
            None
        );
        assert!(matches!(
            rx.recv().await,
            Some(Ok(StreamEvent::Error { .. }))
        ));
        assert!(rx.try_recv().is_err(), "do not report twice");
    }

    #[tokio::test]
    async fn backoff_ends_on_consumer_drop() {
        use std::time::Duration;
        let (outer, rx) = mpsc::channel(1);
        let wait = wait_to_retry(&outer, Duration::from_secs(60));
        tokio::pin!(wait);
        assert!(futures::poll!(&mut wait).is_pending());
        drop(rx);
        assert!(
            !tokio::time::timeout(Duration::from_secs(1), wait)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn tracker_cancellation_consumer_drop_closes_idle_attempt() {
        let (outer_tx, outer_rx) = mpsc::channel::<Result<StreamEvent>>(1);
        let (attempt_tx, guard) = track_attempt_output(outer_tx);
        drop(outer_rx);
        tokio::time::timeout(std::time::Duration::from_millis(100), attempt_tx.closed())
            .await
            .expect("consumer drop must close the attempt even without another event");
        drop(attempt_tx);
        assert!(!guard.finish().await);
    }

    #[tokio::test]
    async fn tracker_cancellation_guard_drop_stops_idle_forwarder() {
        let (outer_tx, _outer_rx) = mpsc::channel::<Result<StreamEvent>>(1);
        let (attempt_tx, guard) = track_attempt_output(outer_tx);
        drop(guard);
        tokio::time::timeout(std::time::Duration::from_millis(100), attempt_tx.closed())
            .await
            .expect("abandoning an attempt must not leave a detached forwarder");
    }

    #[test]
    fn text_and_tool_events_are_replay_visible() {
        assert!(stream_event_is_replay_visible(&StreamEvent::TextDelta(
            "hi".into()
        )));
        assert!(stream_event_is_replay_visible(&StreamEvent::ToolUseStart {
            id: "t1".into(),
            name: "bash".into(),
        }));
        assert!(stream_event_is_replay_visible(&StreamEvent::ThinkingDelta(
            "hmm".into()
        )));
        assert!(stream_event_is_replay_visible(&StreamEvent::MessageEnd {
            stop_reason: None,
        }));
    }

    #[test]
    fn keyed_tool_events_are_replay_visible() {
        for event in [
            StreamEvent::ToolInputDeltaFor {
                id: "a".into(),
                delta: "{".into(),
            },
            StreamEvent::ToolUseEndFor { id: "a".into() },
            StreamEvent::ToolUseSignatureFor {
                id: "a".into(),
                signature: "sig".into(),
            },
        ] {
            assert!(stream_event_is_replay_visible(&event), "{event:?}");
        }
    }

    #[test]
    fn model_metadata_requires_rollback_even_without_text() {
        assert!(stream_event_is_replay_visible(
            &StreamEvent::ResolvedModel {
                model: "actual-upstream-model".into(),
            }
        ));
    }

    #[test]
    fn status_events_are_not_replay_visible() {
        assert!(!stream_event_is_replay_visible(
            &StreamEvent::ConnectionPhase {
                phase: jcode_message_types::ConnectionPhase::Connecting,
            }
        ));
        assert!(!stream_event_is_replay_visible(
            &StreamEvent::StatusDetail {
                detail: "https".into(),
            }
        ));
        assert!(!stream_event_is_replay_visible(
            &StreamEvent::RetryRollback { attempt: 1, max: 3 }
        ));
    }

    #[test]
    fn usage_without_text_requires_an_attempt_boundary_but_is_safe_to_retry() {
        for event in [
            StreamEvent::TokenUsage {
                input_tokens: Some(1),
                output_tokens: Some(2),
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
            StreamEvent::MeteredCost(None),
            StreamEvent::ServiceTier {
                tier: "priority".into(),
                requested: None,
            },
            StreamEvent::CacheWriteTtls(Default::default()),
        ] {
            assert!(stream_event_is_replay_visible(&event));
            assert!(!stream_event_commits_work(&event));
        }
    }

    #[tokio::test]
    async fn tracker_forwards_in_order_and_reports_output() {
        let (outer_tx, mut outer_rx) = mpsc::channel::<Result<StreamEvent>>(8);
        let (attempt_tx, guard) = track_attempt_output(outer_tx.clone());

        attempt_tx
            .send(Ok(StreamEvent::ConnectionPhase {
                phase: jcode_message_types::ConnectionPhase::Connecting,
            }))
            .await
            .unwrap();
        attempt_tx
            .send(Ok(StreamEvent::TextDelta("partial".into())))
            .await
            .unwrap();
        drop(attempt_tx);

        // Guard must report output and only resolve after both events are
        // forwarded, so a rollback sent afterwards is ordered behind them.
        assert!(guard.finish().await);
        let _ = outer_tx
            .send(Ok(StreamEvent::RetryRollback { attempt: 1, max: 3 }))
            .await;

        let first = outer_rx.recv().await.unwrap().unwrap();
        assert!(matches!(first, StreamEvent::ConnectionPhase { .. }));
        let second = outer_rx.recv().await.unwrap().unwrap();
        assert!(matches!(second, StreamEvent::TextDelta(t) if t == "partial"));
        let third = outer_rx.recv().await.unwrap().unwrap();
        assert!(matches!(
            third,
            StreamEvent::RetryRollback { attempt: 1, max: 3 }
        ));
    }

    #[tokio::test]
    async fn tracker_reports_no_output_for_status_only_attempt() {
        let (outer_tx, _outer_rx) = mpsc::channel::<Result<StreamEvent>>(8);
        let (attempt_tx, guard) = track_attempt_output(outer_tx);
        attempt_tx
            .send(Ok(StreamEvent::ConnectionPhase {
                phase: jcode_message_types::ConnectionPhase::Connecting,
            }))
            .await
            .unwrap();
        drop(attempt_tx);
        assert!(!guard.finish().await);
    }

    #[test]
    fn backoff_delay_is_jittered_exponential() {
        for attempt in 1..=3u32 {
            let base = 1000u64;
            let exp = base * (1 << (attempt - 1));
            let lo = (exp as f64 * 0.8) as u64;
            let hi = (exp as f64 * 1.2) as u64 + 1;
            for _ in 0..50 {
                let d = retry_backoff_delay(attempt, base).as_millis() as u64;
                assert!(
                    (lo..=hi).contains(&d),
                    "attempt {attempt}: delay {d} outside [{lo}, {hi}]"
                );
            }
        }
    }
}
