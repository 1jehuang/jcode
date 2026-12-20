//! Agent-side endpoint. Never construct a host provider from client settings.
use super::*;
use crate::message::StreamEvent;
use crate::provider::EventStream;
use futures::StreamExt;

#[derive(Clone)]
pub(super) struct WorkerInference {
    session: String,
    binding: String,
    client_env: String,
    owns_loop: bool,
    handles_tools: bool,
    callbacks: remote_exec::Callbacks,
    model: String,
}

impl WorkerInference {
    pub fn for_turn(session: &str, request: &TurnRequest) -> Result<Arc<dyn Provider>> {
        let context = request
            .context
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Missing worker inference context"))?;
        let binding = context
            .inference_binding
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Missing worker inference binding"))?;
        uuid::Uuid::parse_str(binding)?;
        let client_env = context
            .submitting_client_env
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Missing submitting worker"))?;
        uuid::Uuid::parse_str(client_env)?;
        let model = context
            .route
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Missing worker model"))?
            .model
            .clone();
        Ok(Arc::new(Self {
            session: session.into(),
            binding: binding.into(),
            client_env: client_env.into(),
            owns_loop: context.worker_owns_loop,
            handles_tools: context.worker_handles_tools,
            callbacks: remote_exec::Callbacks::for_coordinator(
                context.worker_owns_loop,
                context.worker_handles_tools,
            ),
            model,
        }))
    }
}

#[async_trait::async_trait]
impl Provider for WorkerInference {
    // A transparent relay. The submitting client checks the bound provider
    // both before dispatch and when the reverse inference request arrives.
    fn supports_video_input(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        messages: &[crate::message::Message],
        tools: &[crate::message::ToolDefinition],
        system: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let stream = remote_exec::infer(
            &self.session,
            &self.client_env,
            &self.binding,
            messages,
            tools,
            system,
            &self.callbacks,
        )
        .await?;
        Ok(checked_stream(stream, self.owns_loop || self.handles_tools))
    }
    fn supports_compaction(&self) -> bool {
        // An agent-style worker manages its own conversation. Raw inference
        // workers rely on the gateway to keep the native history in budget.
        !self.owns_loop && !self.handles_tools
    }
    fn handles_tools_internally(&self) -> bool {
        self.handles_tools
    }
    fn native_result_sender(&self) -> Option<crate::provider::NativeToolResultSender> {
        self.callbacks.sender()
    }
    fn owns_agent_loop(&self) -> bool {
        self.owns_loop
    }
    fn name(&self) -> &str {
        "worker"
    }
    fn model(&self) -> String {
        self.model.clone()
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            callbacks: remote_exec::Callbacks::new(self.owns_loop, self.handles_tools),
            ..self.clone()
        })
    }
}

/// Losing the reverse connection is not a transient upstream model error.
/// The submitted inference may still be running, and an agent-style worker
/// may already have executed tools even before emitting its first event.
fn checked_stream(mut stream: EventStream, owns_loop: bool) -> EventStream {
    Box::pin(async_stream::stream! {
        let mut ended = false;
        let mut may_have_executed = owns_loop;
        while let Some(item) = stream.next().await {
            match item {
                Err(error) => {
                    let error = if error.to_string() == "inference worker disconnected" {
                        error.context("hosted turn outcome unknown: inference worker disconnected")
                    } else if may_have_executed || ended {
                        error.context("hosted turn outcome unknown: worker failed after dispatch")
                    } else {
                        // The gateway agent can recover a raw provider's current
                        // inference in place, just as a local agent would.
                        error
                    };
                    yield Err(error);
                    return;
                }
                Ok(StreamEvent::Error { message, retry_after_secs }) => {
                    // StreamEvent::Error normally enters network recovery even
                    // for providers that own their own agent loop.
                    if may_have_executed || ended {
                        yield Err(anyhow::Error::msg(message)
                            .context("hosted turn outcome unknown: worker failed after dispatch"));
                    } else {
                        yield Ok(StreamEvent::Error { message, retry_after_secs });
                    }
                    return;
                }
                Ok(event) => {
                    match event {
                        StreamEvent::MessageEnd { .. } => ended = true,
                        StreamEvent::RetryRollback { .. } => ended = false,
                        _ if crate::network_retry::stream_event_commits_work(&event) => {
                            may_have_executed = true;
                        }
                        _ => {}
                    }
                    yield Ok(event);
                }
            }
        }
        // InferEnd closes the RPC, not necessarily the model stream. Never
        // commit truncated text or execute a partially received tool request.
        if !ended {
            yield Err(anyhow::anyhow!("hosted turn outcome unknown: worker inference ended without message completion"));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network_retry::{HostedTurnStop, classify_network_interruption, hosted_turn_stop};
    use tokio::io::{AsyncBufReadExt, BufReader, duplex, split};
    use tokio::time::{Duration, timeout};

    fn assert_unknown(error: anyhow::Error) {
        assert_eq!(
            hosted_turn_stop(&error.to_string()),
            Some(HostedTurnStop::Unknown)
        );
        assert!(classify_network_interruption(error.as_ref()).is_none());
    }

    #[tokio::test]
    async fn dispatched_worker_disconnect_is_not_a_provider_retry() {
        let worker = WorkerInference {
            session: "gateway-worker-connection-loss".into(),
            binding: uuid::Uuid::new_v4().to_string(),
            client_env: uuid::Uuid::new_v4().to_string(),
            owns_loop: false,
            handles_tools: false,
            callbacks: remote_exec::Callbacks::for_coordinator(false, false),
            model: "fixture".into(),
        };
        let (local, remote) = duplex(8192);
        let (read, write) = split(local);
        let _closed = remote_exec::attach_named_session_worker_stream(
            &worker.session,
            None,
            Some(worker.client_env.clone()),
            read,
            write,
            None,
        )
        .await;
        timeout(Duration::from_secs(5), async {
            let mut stream = worker.complete(&[], &[], "", None).await.unwrap();
            let mut peer = BufReader::new(remote);
            let mut line = String::new();
            peer.read_line(&mut line).await.unwrap();
            let frame: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(frame["type"], "infer");
            assert_eq!(frame["binding"], worker.binding);
            assert_eq!(frame["callback_v1"]["coordinator"], true);
            let mut fork = worker.fork().complete(&[], &[], "", None).await.unwrap();
            line.clear();
            peer.read_line(&mut line).await.unwrap();
            let child: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(child["binding"], worker.binding);
            assert!(child["callback_v1"].get("coordinator").is_none());
            drop(peer);
            for stream in [&mut stream, &mut fork] {
                assert_unknown(stream.next().await.unwrap().unwrap_err());
                assert!(stream.next().await.is_none());
            }
        })
        .await
        .unwrap();
        remote_exec::unregister_session_worker(&worker.session).await;
    }

    #[tokio::test]
    async fn only_raw_provider_network_errors_reach_inference_recovery() {
        let failure = || Err(anyhow::anyhow!("connection reset by peer"));
        let event = || {
            Ok(StreamEvent::Error {
                message: "connection reset by peer".into(),
                retry_after_secs: None,
            })
        };
        for item in [failure(), event()] {
            let mut stream = checked_stream(Box::pin(futures::stream::iter([item])), true);
            assert_unknown(stream.next().await.unwrap().unwrap_err());
            assert!(stream.next().await.is_none());
        }
        let mut raw = checked_stream(Box::pin(futures::stream::iter([failure()])), false);
        let error = raw.next().await.unwrap().unwrap_err();
        assert!(classify_network_interruption(error.as_ref()).is_some());
        assert!(raw.next().await.is_none());
        let mut raw = checked_stream(Box::pin(futures::stream::iter([event()])), false);
        assert!(matches!(
            raw.next().await,
            Some(Ok(StreamEvent::Error { .. }))
        ));
        assert!(raw.next().await.is_none());
    }

    #[tokio::test]
    async fn rollback_needs_a_new_completion_before_worker_eof() {
        for complete in [false, true] {
            let end = || Ok(StreamEvent::MessageEnd { stop_reason: None });
            let mut events = vec![
                end(),
                Ok(StreamEvent::RetryRollback { attempt: 1, max: 3 }),
                Ok(StreamEvent::TextDelta("second".into())),
            ];
            if complete {
                events.push(end());
            }
            let mut stream = checked_stream(Box::pin(futures::stream::iter(events)), false);
            assert!(matches!(
                stream.next().await,
                Some(Ok(StreamEvent::MessageEnd { .. }))
            ));
            assert!(matches!(
                stream.next().await,
                Some(Ok(StreamEvent::RetryRollback { attempt: 1, max: 3 }))
            ));
            assert!(matches!(
                stream.next().await,
                Some(Ok(StreamEvent::TextDelta(_)))
            ));
            let last = stream.next().await.unwrap();
            if complete {
                assert!(matches!(last, Ok(StreamEvent::MessageEnd { .. })));
            } else {
                assert_unknown(last.unwrap_err());
            }
            assert!(stream.next().await.is_none());
        }
    }
}
