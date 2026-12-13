//! Multiplex model events on a session's reverse connection, never a command worker.
use super::*;
use crate::message::{Message, StreamEvent, ToolDefinition};
use crate::provider::EventStream;

type Events = mpsc::UnboundedSender<Result<StreamEvent>>;

#[derive(Clone, Default)]
pub(super) struct PendingStreams(Arc<StdMutex<HashMap<u64, Events>>>);

fn deliver(tx: &Events, event: Result<StreamEvent>) {
    if tx.send(event).is_err() {
        crate::logging::debug("Inference stream receiver already closed");
    }
}

impl PendingStreams {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Events>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn event(&self, id: u64, event: StreamEvent) {
        if let Some(tx) = self.lock().get(&id) {
            deliver(tx, Ok(event));
        }
    }

    pub(super) fn end(&self, id: u64, error: Option<String>) {
        if let Some(tx) = self.lock().remove(&id)
            && let Some(error) = error
        {
            deliver(&tx, Err(anyhow::Error::msg(error)));
        }
    }

    pub(super) fn disconnect(&self) {
        for (_, tx) in self.lock().drain() {
            deliver(&tx, Err(anyhow::anyhow!("inference worker disconnected")));
        }
    }
}

struct CancelInference {
    client: std::sync::Weak<Client>,
    id: u64,
}

impl Drop for CancelInference {
    fn drop(&mut self) {
        if let Some(client) = self.client.upgrade()
            && client.inference.lock().remove(&self.id).is_some()
            && client.frames.send(Frame::Cancel { id: self.id }).is_err()
        {
            crate::logging::debug("Inference worker already disconnected during cancellation");
        }
    }
}

pub(crate) async fn infer(
    session_id: &str,
    client_env: &str,
    binding: &str,
    messages: &[Message],
    tools: &[ToolDefinition],
    system: &str,
) -> Result<EventStream> {
    anyhow::ensure!(!binding.trim().is_empty(), "missing inference binding");
    let client = {
        let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
        envs.get(session_id)
            .into_iter()
            .flat_map(|entry| entry.envs.values())
            .filter(|slot| slot.online())
            .filter_map(|slot| slot.client.as_ref())
            .find(|client| client.client_env.as_deref() == Some(client_env))
            .cloned()
            .context("no attached inference worker for session")?
    };
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = mpsc::unbounded_channel();
    client.inference.lock().insert(id, tx);
    // Capture before the first poll so even an unused stream cancels its request.
    let guard = CancelInference {
        client: Arc::downgrade(&client),
        id,
    };
    client
        .frames
        .send(Frame::Infer {
            id,
            binding: binding.to_owned(),
            messages: messages.to_vec(),
            tools: tools.to_vec(),
            system: system.to_owned(),
        })
        .map_err(|_| anyhow::anyhow!("inference worker disconnected"))?;
    Ok(Box::pin(futures::stream::unfold(
        (rx, guard),
        |(mut rx, guard)| async move { rx.recv().await.map(|item| (item, (rx, guard))) },
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use tokio::io::{DuplexStream, duplex, split};
    use tokio::time::{Duration, timeout};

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
