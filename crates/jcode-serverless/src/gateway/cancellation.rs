//! Turn-token cancellation, separate from transport connection lifetime.
use super::*;
use tokio::sync::watch;

type Key = (String, String, String);
#[derive(Default)]
struct State {
    active: HashMap<Key, watch::Sender<bool>>,
    cancelled: HashMap<Key, Instant>,
}
#[derive(Default)]
pub(super) struct TurnCancellations(StdMutex<State>);
pub(super) struct ActiveTurn {
    registry: Arc<TurnCancellations>,
    key: Key,
    pub(super) signal: watch::Receiver<bool>,
}
impl TurnCancellations {
    /// Only identities leave the registry, never turn/cancellation tokens.
    pub(super) fn working_sessions(&self) -> Vec<(String, String)> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .keys()
            .map(|(tenant, session, _)| (tenant.clone(), session.clone()))
            .collect()
    }

    pub(super) fn register(
        self: &Arc<Self>,
        tenant: &str,
        session: &str,
        token: &str,
    ) -> Result<ActiveTurn> {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        anyhow::ensure!(
            !state
                .active
                .keys()
                .any(|(t, s, _)| t == tenant && s == session),
            "session already has an active turn"
        );
        state
            .cancelled
            .retain(|_, at| at.elapsed() < Duration::from_secs(60));
        let key = (tenant.to_string(), session.to_string(), token.to_string());
        let cancelled = state.cancelled.contains_key(&key);
        let (sender, signal) = watch::channel(cancelled);
        state.active.insert(key.clone(), sender);
        Ok(ActiveTurn {
            registry: Arc::clone(self),
            key,
            signal,
        })
    }

    pub(super) fn cancel(&self, tenant: &str, session: &str, token: &str) -> Result<()> {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let key = (tenant.to_string(), session.to_string(), token.to_string());
        if let Some(signal) = state.active.get(&key) {
            signal.send_replace(true);
            return Ok(());
        }
        // Stop may win the race against the turn POST. Retain a bounded,
        // short-lived tombstone so the late POST cannot execute after Stop.
        state
            .cancelled
            .retain(|_, at| at.elapsed() < Duration::from_secs(60));
        anyhow::ensure!(
            state
                .cancelled
                .keys()
                .filter(|(owner, _, _)| owner == tenant)
                .count()
                < 256
                || state.cancelled.contains_key(&key),
            "too many cancellation requests"
        );
        state.cancelled.insert(key, Instant::now());
        Ok(())
    }
}
impl Drop for ActiveTurn {
    fn drop(&mut self) {
        self.registry
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .active
            .remove(&self.key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_is_scoped_by_tenant_session_and_turn() {
        let registry = Arc::new(TurnCancellations::default());
        let mut first = registry.register("a", "s", "one").unwrap();
        let other = registry.register("b", "s", "one").unwrap();
        let mut working = registry.working_sessions();
        working.sort();
        assert_eq!(
            working,
            [("a".into(), "s".into()), ("b".into(), "s".into())]
        );
        registry.cancel("a", "s", "one").unwrap();
        first.signal.wait_for(|cancelled| *cancelled).await.unwrap();
        assert!(!*other.signal.borrow());
        drop(first);
        assert_eq!(registry.working_sessions(), [("b".into(), "s".into())]);
        let next = registry.register("a", "s", "two").unwrap();
        registry.cancel("a", "s", "one").unwrap();
        assert!(
            !*next.signal.borrow(),
            "late Stop must not cancel the next turn"
        );
    }

    #[test]
    fn pending_cancel_budget_is_tenant_scoped_and_never_blocks_active_stop() {
        let registry = Arc::new(TurnCancellations::default());
        let active = registry.register("full", "active", "live").unwrap();
        for index in 0..256 {
            registry
                .cancel("full", "pending", &index.to_string())
                .unwrap();
        }
        assert!(registry.cancel("full", "pending", "overflow").is_err());
        registry.cancel("other", "pending", "new").unwrap();
        registry.cancel("full", "active", "live").unwrap();
        assert!(*active.signal.borrow());
    }

    #[test]
    fn precancel_is_retained_and_disconnect_is_not_cancellation() {
        let registry = Arc::new(TurnCancellations::default());
        registry.cancel("a", "s", "before-post").unwrap();
        let precancelled = registry.register("a", "s", "before-post").unwrap();
        assert!(*precancelled.signal.borrow());
        drop(precancelled);
        let disconnected = registry.register("a", "s", "disconnect").unwrap();
        assert!(!*disconnected.signal.borrow());
        assert!(registry.register("a", "s", "concurrent").is_err());
        drop(disconnected);
        let next = registry.register("a", "s", "concurrent").unwrap();
        assert!(!*next.signal.borrow());
    }
}

pub(super) async fn handle_cancel(
    stream: &mut TcpStream,
    ctx: &TenantContext,
    method: &str,
    session_id: &str,
    turn_id: &str,
    metrics: &Arc<StdMutex<GatewayMetrics>>,
) -> Result<()> {
    if method != "POST" {
        return respond(
            stream,
            "405 Method Not Allowed",
            "text/plain",
            b"method not allowed",
        )
        .await;
    }
    if !valid_session_id(session_id) || !valid_session_id(turn_id) {
        return respond(
            stream,
            "400 Bad Request",
            "text/plain",
            b"invalid session or turn id",
        )
        .await;
    }
    let registry = Arc::clone(
        &metrics
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .cancellations,
    );
    match registry.cancel(ctx.tenant_id.as_key(), session_id, turn_id) {
        Ok(()) => {
            respond(
                stream,
                "202 Accepted",
                "application/json",
                br#"{"cancelled":true}"#,
            )
            .await
        }
        Err(_) => {
            respond(
                stream,
                "429 Too Many Requests",
                "text/plain",
                b"too many cancellation requests",
            )
            .await
        }
    }
}
