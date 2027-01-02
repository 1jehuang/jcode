//! Multiplex model events on a session's reverse connection, never a command worker.
use super::*;
use crate::message::{Message, StreamEvent, ToolDefinition};
use crate::provider::EventStream;
use jcode_serverless::gateway::{InferenceCursor, InferenceLog};

use crate::provider::{NativeToolResult, NativeToolResultSender};
use std::time::Duration;
use tokio_util::task::AbortOnDropHandle;

pub(super) const CALLBACK_LIMIT: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Copy, Serialize, Deserialize, Default)]
pub(super) struct Mode {
    pub(super) owns_loop: bool,
    pub(super) handles_tools: bool,
    /// Display scope only. Forks share the binding, not the coordinator's UI.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) coordinator: bool,
    // The gateway opts in only on the exact worker that offered the job pin.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) job_v1: bool,
}

/// One provider instance exposes at most one active result channel. Each fork
/// has its own slot. Only the stream awaiting that exact receipt holds a sender.
#[derive(Clone, Default)]
pub(crate) struct Callbacks {
    log: InferenceLog,
    mode: Mode,
    slot: Arc<StdMutex<Option<mpsc::WeakSender<NativeToolResult>>>>,
}

impl Callbacks {
    pub(crate) fn new(owns_loop: bool, handles_tools: bool) -> Self {
        Self {
            mode: Mode {
                owns_loop,
                handles_tools,
                coordinator: false,
                job_v1: false,
            },
            ..Default::default()
        }
    }
    pub(crate) fn for_coordinator(owns_loop: bool, handles_tools: bool) -> Self {
        let mut callbacks = Self::new(owns_loop, handles_tools);
        callbacks.mode.coordinator = true;
        callbacks.log = InferenceLog::capture();
        callbacks
    }
    pub(crate) fn fork(&self) -> Self {
        Self {
            log: self.log.clone(),
            ..Self::new(self.mode.owns_loop, self.mode.handles_tools)
        }
    }
    pub(crate) fn sender(&self) -> Option<NativeToolResultSender> {
        self.slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()?
            .upgrade()
            .filter(|tx| !tx.is_closed())
    }
    fn begin(
        &self,
        request: &transport::Request,
    ) -> Result<(
        NativeToolResultSender,
        AbortOnDropHandle<Option<NativeToolResult>>,
    )> {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        anyhow::ensure!(
            (request.client.inference_link.get().is_some() || !request.closed.is_cancelled())
                && !self.mode.owns_loop,
            "unexpected native callback"
        );
        anyhow::ensure!(
            slot.as_ref()
                .and_then(mpsc::WeakSender::upgrade)
                .is_none_or(|tx| tx.is_closed()),
            "overlapping worker callbacks"
        );
        let (tx, mut rx) = mpsc::channel(1);
        *slot = Some(tx.downgrade());
        let closed = if request.client.inference_link.get().is_some() {
            // The job reader, not an individual socket, owns this waiter.
            tokio_util::sync::CancellationToken::new()
        } else {
            request.closed.clone()
        };
        // While the agent executes a tool it is not polling this stream. Drop
        // the receiver independently so sender.closed() stops foreground work.
        let waiter = AbortOnDropHandle::new(tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = closed.cancelled() => None,
                _ = tokio::time::sleep(CALLBACK_LIMIT) => None,
                result = rx.recv() => result,
            }
        }));
        Ok((tx, waiter))
    }
}

pub(super) fn submit(
    session_id: &str,
    client_env: &str,
    log: &InferenceLog,
    prepare: impl FnOnce() -> Frame,
) -> Result<(transport::Request, InferenceCursor)> {
    const MISSING: &str = "no attached inference worker for session";
    let (name, client) = {
        let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
        let (name, client) = submitting_slot(envs.get(session_id), client_env)?.context(MISSING)?;
        (name.to_owned(), client.clone())
    };
    // Clone large model contexts outside the registry lock. An old socket can
    // stay online to drain prior requests, but must not accept a new Infer.
    let mut frame = prepare();
    let Frame::Infer {
        id, callback_v1, ..
    } = &mut frame
    else {
        anyhow::bail!("not an inference")
    };
    let link = client.inference_link.get().copied();
    if let Some(mode) = callback_v1 {
        mode.job_v1 = link.is_some();
    }
    let cursor = log.start(*id, link)?;
    let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    let (slot, current) = submitting_slot(envs.get(session_id), client_env)?.context(MISSING)?;
    anyhow::ensure!(name == slot && Arc::ptr_eq(&client, current), MISSING);
    let result = client.submit(frame);
    // Cursor cleanup can write an interrupted milestone on failure.
    drop(envs);
    match result {
        Err(_) if !client.online() => anyhow::bail!(MISSING),
        result => result.map(|request| (request, cursor)),
    }
}

pub(crate) async fn infer(
    session_id: &str,
    client_env: &str,
    binding: &str,
    messages: &[Message],
    tools: &[ToolDefinition],
    system: &str,
    callbacks: &Callbacks,
) -> Result<EventStream> {
    anyhow::ensure!(!binding.trim().is_empty(), "missing inference binding");
    let callbacks = callbacks.clone();
    // Capture the request before the first poll. Dropping an unused stream
    // cancels its exact RPC as well.
    let (request, cursor) = submit(session_id, client_env, &callbacks.log, || Frame::Infer {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        binding: binding.to_owned(),
        messages: messages.to_vec(),
        tools: tools.to_vec(),
        system: system.to_owned(),
        callback_v1: Some(callbacks.mode),
    })?;
    let mut request = inference_reader::Reader::new(request, session_id, client_env, cursor);
    Ok(Box::pin(async_stream::try_stream! {
        let mut seen = std::collections::HashSet::new();
        loop {
            let frame = request.recv(CALLBACK_LIMIT).await?;
            match frame {
                Frame::InferEvent { event, input_includes_cache, .. } => {
                    if matches!(*event, StreamEvent::NativeToolCall { .. }) {
                        Err(anyhow::anyhow!("hosted turn outcome unknown: legacy worker cannot return native receipts"))?;
                    }
                    if let (StreamEvent::TokenUsage { .. }, Some(inclusive)) = (&*event, input_includes_cache) {
                        yield StreamEvent::InputIncludesCache(inclusive);
                    }
                    yield *event;
                }
                Frame::InferCallback { request_id, tool_name, input, .. } => {
                    if request_id.trim().is_empty() || !seen.insert(request_id.clone()) {
                        Err(anyhow::anyhow!("hosted turn outcome unknown: invalid or duplicate worker callback"))?;
                    }
                    let (sender, waiter) = callbacks.begin(&request.request)
                        .context("hosted turn outcome unknown: worker callback unavailable")?;
                    let call = StreamEvent::NativeToolCall { request_id: request_id.clone(), tool_name, input };
                    // The agent may spend minutes in the tool before polling
                    // again. Keep the reader's grace clock and repair live now.
                    let receipt = if request.request.client.inference_link.get().is_some() {
                        let exchange = AbortOnDropHandle::new(tokio::spawn(async move {
                            let receipt = request.callback(waiter).await;
                            (request, receipt)
                        }));
                        yield call;
                        drop(sender);
                        let (reader,result) = exchange.await
                            .context("hosted turn outcome unknown: callback reader stopped")?;
                        request = reader;
                        result
                    } else {
                        yield call;
                        drop(sender);
                        waiter.await.map_err(anyhow::Error::from)
                    }.context("hosted turn outcome unknown: native callback waiter failed")?
                        .filter(|receipt| receipt.request_id == request_id)
                        .context("hosted turn outcome unknown: missing or mismatched native tool receipt")?;
                    let content = if receipt.is_error {
                        receipt.result.error
                    } else {
                        receipt.result.output
                    }.context("hosted turn outcome unknown: empty callback payload")?;
                    request.send_receipt(request_id, content, receipt.is_error)
                        .context("hosted turn outcome unknown: native tool receipt delivery failed")?;
                }
                Frame::InferEnd { error, .. } => {
                    if let Some(error) = error { Err(anyhow::Error::msg(error))?; }
                    break;
                }
                _ => Err(anyhow::anyhow!("hosted turn outcome unknown: wrong inference reply kind"))?,
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use tokio::io::{DuplexStream, duplex, split};
    use tokio::time::{Duration, timeout};

    #[test]
    fn legacy_callbacks_do_not_claim_coordinator_scope() {
        let legacy = serde_json::json!({"owns_loop": false, "handles_tools": true});
        let mode: Mode = serde_json::from_value(legacy.clone()).unwrap();
        assert!(!mode.coordinator);
        assert_eq!(
            serde_json::to_value(Callbacks::new(false, true).mode).unwrap(),
            legacy
        );
    }

    async fn infer(
        session: &str,
        client_env: &str,
        binding: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
    ) -> Result<EventStream> {
        super::infer(
            session,
            client_env,
            binding,
            messages,
            tools,
            system,
            &Callbacks::default(),
        )
        .await
    }

    async fn read(peer: &mut BufReader<DuplexStream>) -> Frame {
        let mut line = String::new();
        timeout(Duration::from_secs(5), peer.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn send(peer: &mut BufReader<DuplexStream>, frame: Frame) {
        let mut line = serde_json::to_vec(&frame).unwrap();
        line.push(b'\n');
        peer.get_mut().write_all(&line).await.unwrap();
    }

    #[tokio::test]
    async fn multiplex_cancel_and_disconnect() {
        let session = "infer-multiplex";
        let binding = uuid::Uuid::new_v4().to_string();
        register_session_worker(session, "exit 1", None);
        assert!(
            infer(session, "submitter", &binding, &[], &[], "")
                .await
                .is_err()
        );
        let (local, remote) = duplex(8192);
        let (r, w) = split(local);
        let _closed =
            attach_named_session_worker_stream(session, None, Some("submitter".into()), r, w, None)
                .await;
        // Switching execution workspaces must not send model context to them.
        let (other, _peer) = duplex(8192);
        let (r, w) = split(other);
        let _other = attach_named_session_worker_stream(
            session,
            Some("other".into()),
            Some("other".into()),
            r,
            w,
            None,
        )
        .await;
        switch_env(session, "other").await.unwrap();
        let mut peer = BufReader::new(remote);
        assert!(infer(session, "submitter", "", &[], &[], "").await.is_err());
        let mut first = infer(
            session,
            "submitter",
            &binding,
            &[Message::user("hello")],
            &[ToolDefinition::new("read", "test", serde_json::json!({}))],
            "prompt",
        )
        .await
        .unwrap();
        let Frame::Infer {
            id,
            binding: key,
            messages,
            tools,
            system,
            callback_v1: Some(_),
        } = read(&mut peer).await
        else {
            panic!()
        };
        assert_eq!(key, binding);
        assert_eq!(messages.len(), 1);
        assert_eq!(tools[0].name, "read");
        assert_eq!(system, "prompt");
        let request = || infer(session, "submitter", &binding, &[], &[], "");
        drop(request().await.unwrap());
        let Frame::Infer { id: second, .. } = read(&mut peer).await else {
            panic!()
        };
        assert_ne!(id, second);
        assert!(matches!(read(&mut peer).await, Frame::Cancel {id} if id == second));
        send(
            &mut peer,
            Frame::InferEvent {
                id,
                input_includes_cache: None,
                event: Box::new(StreamEvent::TextDelta("hi".into())),
            },
        )
        .await;
        assert!(matches!(first.next().await, Some(Ok(StreamEvent::TextDelta(s))) if s == "hi"));
        send(&mut peer, Frame::InferEnd { id, error: None }).await;
        assert!(first.next().await.is_none());
        let mut a = request().await.unwrap();
        let mut b = request().await.unwrap();
        drop(peer);
        for stream in [&mut a, &mut b] {
            assert!(
                timeout(Duration::from_secs(5), stream.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap_err()
                    .to_string()
                    .contains("disconnected")
            );
            assert!(stream.next().await.is_none());
        }
        unregister_session_worker(session).await;
    }

    #[tokio::test]
    async fn unbound_worker_rejects_inference() {
        let session = "infer-unbound";
        let (local, remote) = duplex(8192);
        let (r, w) = split(local);
        let _closed =
            attach_named_session_worker_stream(session, None, Some("submitter".into()), r, w, None)
                .await;
        let (r, w) = split(remote);
        let task = tokio::spawn(worker::run_worker_inner(r, w, false));
        let mut stream = infer(session, "submitter", "unknown", &[], &[], "")
            .await
            .unwrap();
        let error = timeout(Duration::from_secs(10), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains("bound reverse worker"));
        assert!(stream.next().await.is_none());
        unregister_session_worker(session).await;
        timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}
