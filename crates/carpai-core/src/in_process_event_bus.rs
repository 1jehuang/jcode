//! Layer 1: Local implementation of EventBus trait
//!
//! In-process event bus using tokio::broadcast for pub/sub communication.
//! Supports typed events via EventBusExt and raw JSON events via publish_json.

use async_trait::async_trait;
use carpai_internal::{BusEventEnvelope, BusHealth, BusSubscriber, EventBus, EventBusError};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::broadcast;

/// Layer 1: In-process event bus using tokio::broadcast
pub struct InProcessEventBus {
    /// Channel capacity
    capacity: usize,
    /// Publisher for broadcasting events
    tx: broadcast::Sender<String>,
    /// Total events published (monotonic counter)
    events_published: Arc<AtomicU64>,
    /// Total events dropped (monotonic counter)
    events_dropped: Arc<AtomicU64>,
    /// Start time
    started_at: tokio::time::Instant,
}

impl InProcessEventBus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity);
        Self {
            capacity,
            tx,
            events_published: Arc::new(AtomicU64::new(0)),
            events_dropped: Arc::new(AtomicU64::new(0)),
            started_at: tokio::time::Instant::now(),
        }
    }
}

#[async_trait]
impl EventBus for InProcessEventBus {
    async fn publish_json(
        &self,
        event_type: &str,
        payload: &str,
    ) -> Result<(), EventBusError> {
        let envelope = BusEventEnvelope {
            event_type: event_type.to_string(),
            payload: payload.to_string(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
        };
        let json = serde_json::to_string(&envelope)
            .map_err(|e| EventBusError::Internal(anyhow::anyhow!("Serialization: {}", e)))?;

        match self.tx.send(json) {
            Ok(n) => {
                self.events_published.fetch_add(1, Ordering::Relaxed);
                // If n > 0, n subscribers received it
                if n == 0 {
                    self.events_dropped.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }
            Err(broadcast::error::SendError(_)) => {
                self.events_dropped.fetch_add(1, Ordering::Relaxed);
                Err(EventBusError::PublishFailed("Channel closed".into()))
            }
        }
    }

    async fn subscribe(
        &self,
        _event_type: &str,
    ) -> Result<Box<dyn BusSubscriber + Send>, EventBusError> {
        let rx = self.tx.subscribe();
        Ok(Box::new(BroadcastSubscriber { rx }))
    }

    fn subscriber_count(&self, _event_type: &str) -> usize {
        self.tx.receiver_count()
    }

    fn health_check(&self) -> BusHealth {
        BusHealth {
            healthy: true,
            backend: "in-process-tokio-broadcast".into(),
            total_subscribers: self.tx.receiver_count(),
            events_published_total: self.events_published.load(Ordering::Relaxed),
            events_dropped_total: self.events_dropped.load(Ordering::Relaxed),
            uptime_secs: self.started_at.elapsed().as_secs(),
        }
    }

    fn clone_box(&self) -> Arc<dyn EventBus> {
        Arc::new(InProcessEventBus::new(self.capacity))
    }
}

/// Subscriber that wraps tokio::broadcast::Receiver
struct BroadcastSubscriber {
    rx: broadcast::Receiver<String>,
}

#[async_trait]
impl BusSubscriber for BroadcastSubscriber {
    async fn recv(&mut self) -> Result<BusEventEnvelope, EventBusError> {
        loop {
            match self.rx.recv().await {
                Ok(json) => {
                    if let Ok(envelope) = serde_json::from_str::<BusEventEnvelope>(&json) {
                        return Ok(envelope);
                    }
                    // If deserialization fails, try next message
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => {
                    return Err(EventBusError::ChannelClosed);
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    // Log lagged messages and continue
                    tracing::warn!("EventBus subscriber lagged by {} messages", n);
                    continue;
                }
            }
        }
    }

    fn try_recv(&mut self) -> Result<Option<BusEventEnvelope>, EventBusError> {
        match self.rx.try_recv() {
            Ok(json) => {
                match serde_json::from_str::<BusEventEnvelope>(&json) {
                    Ok(envelope) => Ok(Some(envelope)),
                    Err(_) => Ok(None),
                }
            }
            Err(broadcast::error::TryRecvError::Empty) => Ok(None),
            Err(broadcast::error::TryRecvError::Closed) => Err(EventBusError::ChannelClosed),
            Err(broadcast::error::TryRecvError::Lagged(n)) => {
                tracing::warn!("EventBus try_recv lagged by {} messages", n);
                Ok(None)
            }
        }
    }

    fn len(&self) -> usize {
        self.rx.len()
    }
}

impl fmt::Debug for BroadcastSubscriber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BroadcastSubscriber")
            .field("len", &self.rx.len())
            .finish()
    }
}
