//! Reverse worker half of the native callback handshake. No workspace work is
//! requested until the local provider has reserved a place for its own result.
use super::*;
use crate::message::StreamEvent;
use crate::network_retry::{INFERENCE_NO_REPLAY, NativeToolRequests};
use crate::provider::{NativeToolResult, Provider};
use futures::StreamExt;

type ReturnPath = (String, oneshot::Sender<NativeToolResult>);
#[derive(Clone, Default)]
pub(super) struct ReturnPaths(Arc<StdMutex<HashMap<u64, ReturnPath>>>);

struct Waiting<'a>(&'a ReturnPaths, u64);
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.lock().remove(&self.1);
    }
}

impl ReturnPaths {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, ReturnPath>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A retiring socket may outlive its callback budget for terminal Bash.
    /// Dropping the senders fails the original waits, never fabricates results.
    pub(super) fn expire(&self) -> HashMap<u64, String> {
        self.lock()
            .drain()
            .map(|(id, (request, _))| (id, request))
            .collect()
    }

    pub(super) fn deliver(
        &self,
        id: u64,
        request_id: String,
        content: String,
        is_error: bool,
    ) -> Result<()> {
        let (expected, tx) = self
            .lock()
            .remove(&id)
            .context("unexpected native tool receipt")?;
        anyhow::ensure!(expected == request_id, "mismatched native tool receipt");
        let receipt = if is_error {
            NativeToolResult::error(request_id, content)
        } else {
            NativeToolResult::success(request_id, content)
        };
        tx.send(receipt)
            .map_err(|_| anyhow::anyhow!("native tool receipt arrived after cancellation"))
    }

    pub(super) async fn forward(
        &self,
        id: u64,
        provider: &dyn Provider,
        mode: Option<inference::Mode>,
        mut stream: crate::provider::EventStream,
        results: &mpsc::UnboundedSender<Frame>,
    ) -> Result<()> {
        let mut requests = NativeToolRequests::default();
        let mut ended = false;
        // Capture the accepted transport once per RPC. The active selection
        // may change before the stream is drained, including on another fork.
        let includes_cache = jcode_provider_core::input_includes_cache(provider.name());
        while let Some(event) = stream.next().await {
            let event = event?;
            // Input hashes and local authentication observations are not part
            // of the negotiated worker protocol. Keep the rest of the stream.
            if matches!(
                event,
                StreamEvent::CacheObservation(_)
                    | StreamEvent::InputIncludesCache(_)
                    | StreamEvent::ServingRoute { .. }
                    | StreamEvent::MeteredCost(_)
            ) {
                continue;
            }
            if let StreamEvent::NativeToolCall {
                request_id,
                tool_name,
                input,
            } = event
            {
                anyhow::ensure!(
                    mode.is_some() && !provider.owns_agent_loop() && !ended,
                    "{INFERENCE_NO_REPLAY}: native callback not negotiated or inference already ended"
                );
                let sender = requests.claim(&request_id, provider.native_result_sender())?;
                let permit = sender.try_reserve().context(INFERENCE_NO_REPLAY)?;
                let (tx, rx) = oneshot::channel();
                self.lock().insert(id, (request_id.clone(), tx));
                let _waiting = Waiting(self, id);
                results
                    .send(Frame::InferCallback {
                        id,
                        request_id,
                        tool_name,
                        input,
                    })
                    .map_err(|_| anyhow::anyhow!("inference writer disconnected"))?;
                let receipt = tokio::select! {
                    biased;
                    _ = sender.closed() => anyhow::bail!("{INFERENCE_NO_REPLAY}: provider callback receiver closed"),
                    result = tokio::time::timeout(inference::CALLBACK_LIMIT,rx) => result.context(INFERENCE_NO_REPLAY)?.context(INFERENCE_NO_REPLAY)?,
                };
                anyhow::ensure!(
                    !sender.is_closed(),
                    "{INFERENCE_NO_REPLAY}: native result receiver closed"
                );
                permit.send(receipt);
            } else {
                ended |= matches!(event, StreamEvent::MessageEnd { .. });
                let failed = matches!(event, StreamEvent::Error { .. });
                results
                    .send(Frame::InferEvent {
                        id,
                        input_includes_cache: if matches!(event, StreamEvent::TokenUsage { .. }) {
                            includes_cache
                        } else {
                            None
                        },
                        event: Box::new(event),
                    })
                    .map_err(|_| anyhow::anyhow!("inference writer disconnected"))?;
                if failed {
                    break;
                }
            }
        }
        Ok(())
    }
}
