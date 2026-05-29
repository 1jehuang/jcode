//! Stream keepalive utilities for Server-Sent Events.
//! Adapted from src/agent/streaming.rs, replacing crate::protocol::ServerEvent
//! with a generic PongSender trait.

use std::time::Duration;
use tokio::sync::broadcast;
use tokio::time::{self, MissedTickBehavior};

pub const STREAM_KEEPALIVE_PONG_ID: u64 = u64::MAX;

/// Trait for types that can send a keepalive pong.
pub trait PongSender: Clone + Send + 'static {
    fn send_pong(&self, id: u64);
}

impl PongSender for broadcast::Sender<String> {
    fn send_pong(&self, id: u64) {
        let _ = self.send(format!("__pong__{}", id));
    }
}

fn stream_keepalive_interval() -> Duration {
    if cfg!(test) {
        Duration::from_millis(50)
    } else {
        Duration::from_secs(30)
    }
}

pub fn stream_keepalive_ticker() -> time::Interval {
    let interval = stream_keepalive_interval();
    let mut ticker = time::interval_at(time::Instant::now() + interval, interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    ticker
}

pub fn send_stream_keepalive<T: PongSender>(event_tx: &T) {
    event_tx.send_pong(STREAM_KEEPALIVE_PONG_ID);
}
