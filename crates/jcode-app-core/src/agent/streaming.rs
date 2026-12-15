use super::STREAM_KEEPALIVE_PONG_ID;
use super::{Agent, Role, StreamError, StreamEvent, ToolCall};
use crate::protocol::ServerEvent;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{self, MissedTickBehavior};

impl Agent {
    /// A provider can fail via either the stream's Result or an Error event.
    /// Both must pass the same ownership, retry, and compaction checks.
    pub(super) fn prepare_stream_item(
        &mut self,
        item: anyhow::Result<StreamEvent>,
        committed: bool,
        text: &mut String,
        calls: &mut Vec<ToolCall>,
        results: &mut std::collections::HashMap<String, (String, bool)>,
    ) -> anyhow::Result<StreamEvent> {
        let item = match item {
            Ok(StreamEvent::Error {
                message,
                retry_after_secs,
            }) => Err(StreamError::new(message, retry_after_secs).into()),
            other => other,
        };
        // A relay stream spans many individual inferences. A rollback only
        // replaces the latest, never any earlier completed tool work.
        if !results.is_empty()
            && self.provider.relays_remote_agent_activity()
            && matches!(
                item,
                Err(_)
                    | Ok(StreamEvent::TextDelta(_)
                        | StreamEvent::ToolUseStart { .. }
                        | StreamEvent::RetryRollback { .. }
                        | StreamEvent::SoftInterruptRelayed { .. }
                        | StreamEvent::MessageEnd { .. })
            )
            && let Some((assistant, user)) =
                super::turn_streaming_mpsc::take_relayed_round(text, calls, results)
        {
            self.add_message(Role::Assistant, assistant);
            self.add_message(Role::User, user);
            self.persist_session_best_effort("completed remote tool round");
        }
        if committed && !self.provider.relays_remote_agent_activity() {
            match item {
                Err(error) => return Err(error.context(crate::network_retry::INFERENCE_NO_REPLAY)),
                Ok(StreamEvent::RetryRollback { .. }) => anyhow::bail!(
                    "{}: rejected rollback after execution",
                    crate::network_retry::INFERENCE_NO_REPLAY
                ),
                _ => {}
            }
        }
        item
    }
}

pub(super) fn stream_interruption(error: &anyhow::Error) -> Option<String> {
    if error
        .downcast_ref::<StreamError>()
        .is_some_and(|e| e.retry_after_secs.is_some())
    {
        return None;
    }
    crate::network_retry::classify_network_interruption(error.as_ref())
}

fn stream_keepalive_interval() -> Duration {
    if cfg!(test) {
        Duration::from_millis(50)
    } else {
        Duration::from_secs(30)
    }
}

pub(super) fn stream_keepalive_ticker() -> time::Interval {
    let interval = stream_keepalive_interval();
    let mut ticker = time::interval_at(time::Instant::now() + interval, interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    ticker
}

pub(super) fn send_stream_keepalive_mpsc(event_tx: &mpsc::UnboundedSender<ServerEvent>) {
    let _ = event_tx.send(ServerEvent::Pong {
        id: STREAM_KEEPALIVE_PONG_ID,
        native_ssh_protocol: None,
        capabilities: Vec::new(),
        user_connected_session_ids: None,
        user_connected_session_dirs: None,
    });
}

type StreamUsageSink = fn(&str, &str, &str, Option<&str>, [Option<u64>; 4]);

struct ObservedStreamUsage {
    provider: String,
    model: String,
    counters: [Option<u64>; 4],
}

/// Keep the latest cumulative usage snapshot for one upstream response.
///
/// The drop path also runs when a task is cancelled or an error exits the loop.
/// Capture routing identity when usage arrives, rather than using the requested
/// model or consulting mutable routing state after compaction/tool execution.
pub(super) struct StreamUsageRecorder<
    F: FnMut(&str, &str, &str, Option<&str>, [Option<u64>; 4]) = StreamUsageSink,
> {
    session_id: String,
    observed: Option<ObservedStreamUsage>,
    resolved_model: Option<String>,
    emit: F,
}

impl StreamUsageRecorder {
    pub(super) fn new(session_id: &str) -> Self {
        Self {
            session_id: session_id.to_string(),
            observed: None,
            resolved_model: None,
            emit: record_partial_stream_usage,
        }
    }
}

impl<F: FnMut(&str, &str, &str, Option<&str>, [Option<u64>; 4])> StreamUsageRecorder<F> {
    pub(super) fn observe(&mut self, provider: &str, model: &str, counters: [Option<u64>; 4]) {
        if counters.iter().any(Option::is_some) {
            self.observed = Some(ObservedStreamUsage {
                provider: provider.to_string(),
                model: model.to_string(),
                counters,
            });
        }
    }

    /// Metadata can arrive before or after the usage frame. Keep it until the
    /// attempt is emitted, without changing the user's selected route.
    pub(super) fn resolve_model(&mut self, model: String) {
        let model = model.trim();
        if !model.is_empty() && model.len() <= 256 && !model.chars().any(char::is_control) {
            self.resolved_model = Some(model.to_string());
        }
    }

    pub(super) fn finish(&mut self) {
        let resolved_model = self.resolved_model.take();
        if let Some(usage) = self.observed.take() {
            (self.emit)(
                &self.session_id,
                &usage.provider,
                &usage.model,
                resolved_model.as_deref(),
                usage.counters,
            );
        }
    }
}

impl<F: FnMut(&str, &str, &str, Option<&str>, [Option<u64>; 4])> Drop for StreamUsageRecorder<F> {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Report whatever usage a provider stream reported before it failed.
///
/// The normal `usage_report` is emitted after the stream completes. A stream
/// that errors (or is retried after compaction) still consumed the tokens the
/// provider already reported, so count them. `[input, output, cache_read,
/// cache_creation]`; a no-op when nothing was reported.
pub(super) fn record_partial_stream_usage(
    session_id: &str,
    provider: &str,
    model: &str,
    resolved_model: Option<&str>,
    [input, output, cache_read, cache_creation]: [Option<u64>; 4],
) {
    if input.is_none() && output.is_none() && cache_read.is_none() && cache_creation.is_none() {
        return;
    }
    crate::telemetry::record_provider_usage_with_model_attribution(
        Some(session_id),
        provider,
        model,
        resolved_model,
        crate::telemetry::UsageSource::Agent,
        crate::telemetry::ProviderUsage {
            input_tokens: input.unwrap_or(0),
            output_tokens: output.unwrap_or(0),
            cache_read_input_tokens: cache_read,
            cache_creation_input_tokens: cache_creation,
        },
    );
}

#[cfg(test)]
mod usage_capture_tests {
    use super::*;

    #[test]
    fn response_model_metadata_is_late_bound_and_cleared_between_attempts() {
        let mut reports = Vec::new();
        {
            let mut recorder = StreamUsageRecorder {
                session_id: "session".into(),
                observed: None,
                resolved_model: None,
                emit: |_: &str, _: &str, requested: &str, resolved: Option<&str>, counts| {
                    reports.push((requested.to_string(), resolved.map(str::to_string), counts));
                },
            };
            recorder.observe("openrouter", "high", [Some(20), Some(2), None, None]);
            recorder.resolve_model("anthropic/claude-future-99".into());
            recorder.finish();
            // No metadata on the fallback attempt must not reuse the old ID.
            recorder.observe("openrouter", "high", [Some(30), Some(3), None, None]);
            recorder.finish();
            // Nor can a metadata-only attempt leak into the next response.
            recorder.resolve_model("failed-metadata-only".into());
            recorder.finish();
            recorder.observe("openrouter", "coder", [Some(40), Some(4), None, None]);
            recorder.resolve_model("actual-coder".into());
            recorder.resolve_model("\n\0".into());
            recorder.resolve_model("x".repeat(257));
            // Drop persists the last response with its valid metadata.
        }
        assert_eq!(reports.len(), 3);
        assert_eq!(reports[0].0, "high");
        assert_eq!(reports[0].1.as_deref(), Some("anthropic/claude-future-99"));
        assert_eq!(reports[1].1, None);
        assert_eq!(reports[2].0, "coder");
        assert_eq!(reports[2].1.as_deref(), Some("actual-coder"));
        assert_eq!(reports[2].2, [Some(40), Some(4), None, None]);
    }

    #[test]
    fn metadata_without_usage_does_not_invent_a_report() {
        let mut recorder = StreamUsageRecorder {
            session_id: "session".into(),
            observed: None,
            resolved_model: None,
            emit: |_: &str, _: &str, _: &str, _: Option<&str>, _| panic!("metadata is not usage"),
        };
        recorder.resolve_model("actual-model".into());
    }

    #[test]
    fn cumulative_usage_is_emitted_once_with_observed_fallback_identity() {
        let mut reports = Vec::new();
        {
            let mut recorder = StreamUsageRecorder {
                session_id: "worker-session".to_string(),
                observed: None,
                resolved_model: None,
                emit: |session: &str, provider: &str, model: &str, _: Option<&str>, counts| {
                    reports.push((
                        session.to_string(),
                        provider.to_string(),
                        model.to_string(),
                        counts,
                    ));
                },
            };
            recorder.observe("anthropic", "requested", [Some(10), Some(1), None, None]);
            recorder.observe(
                "anthropic",
                "served-fallback",
                [Some(10), Some(5), Some(100), None],
            );
            recorder.finish();
            recorder.finish();
        }
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].0, "worker-session");
        assert_eq!(reports[0].2, "served-fallback");
        assert_eq!(reports[0].3, [Some(10), Some(5), Some(100), None]);
    }

    #[test]
    fn error_exit_preserves_cached_only_usage_without_inventing_unreported_tokens() {
        let mut reports = Vec::new();
        let result: Result<(), ()> = {
            let mut recorder = StreamUsageRecorder {
                session_id: "worker-session".to_string(),
                observed: None,
                resolved_model: None,
                emit: |_: &str, _: &str, _: &str, _: Option<&str>, counts| reports.push(counts),
            };
            recorder.observe("anthropic", "model", [None, None, None, Some(20)]);
            Err(())
        };
        assert!(result.is_err());
        assert_eq!(reports, vec![[None, None, None, Some(20)]]);
        {
            let _unobserved = StreamUsageRecorder {
                session_id: "worker-session".to_string(),
                observed: None,
                resolved_model: None,
                emit: |_: &str, _: &str, _: &str, _: Option<&str>, _| {
                    panic!("invented unreported usage")
                },
            };
        }
    }

    #[tokio::test]
    async fn aborting_a_stream_task_preserves_already_observed_usage() {
        let reports = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = reports.clone();
        let (ready, observed) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let mut recorder = StreamUsageRecorder {
                session_id: "worker-session".to_string(),
                observed: None,
                resolved_model: None,
                emit: move |_: &str, _: &str, _: &str, _: Option<&str>, counts| {
                    captured.lock().unwrap().push(counts)
                },
            };
            recorder.observe(
                "openai",
                "served-model",
                [Some(100), Some(7), Some(90), None],
            );
            ready.send(()).unwrap();
            std::future::pending::<()>().await;
            recorder.finish();
        });
        observed.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(
            *reports.lock().unwrap(),
            vec![[Some(100), Some(7), Some(90), None]]
        );
    }
}
