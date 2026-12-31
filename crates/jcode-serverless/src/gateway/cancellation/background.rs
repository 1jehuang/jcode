//! One-shot requests to the foreground owner of a *specific* remote Bash
//! receipt. Display events, session-wide interrupts and detached workers are
//! not authority to hand anything off.
use super::{LiveProgress, TurnCancellations, current_progress};
use std::sync::{Arc, Weak};
use tokio::sync::oneshot;

pub(super) type Request = oneshot::Sender<oneshot::Sender<()>>;

/// Captured on the executor task, then moved into just the top-level Bash
/// task. No listener exists until that task has dispatched the real command.
pub struct LiveBashHandoff {
    progress: Weak<LiveProgress>,
    call_id: String,
}

impl LiveBashHandoff {
    pub(in crate::gateway) fn valid_id(id: &str) -> bool {
        !id.is_empty() && id.len() <= 512 && id.bytes().all(|b| b.is_ascii_graphic())
    }

    pub fn capture(session: &str, call_id: &str) -> Option<Self> {
        let progress = current_progress()?;
        (progress.bash_scope.get()? == session && Self::valid_id(call_id)).then(|| Self {
            progress: Arc::downgrade(&progress),
            call_id: call_id.to_owned(),
        })
    }

    /// Poll alongside the original receipt, never instead of it. Dropping the
    /// waiter rejects any racing request. Acknowledge *only* after adoption.
    pub async fn requested(self, session: &str, call_id: &str) -> Option<oneshot::Sender<()>> {
        let receive = {
            let progress = self.progress.upgrade()?;
            if progress.bash_scope.get()? != session || self.call_id != call_id {
                return None;
            }
            let mut calls = progress
                .bash_handoffs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            // Keep spent IDs until this leg ends. A late swipe must not affect
            // a different command even if a provider reuses the same ID.
            if let Some(duplicate) = calls.get_mut(call_id) {
                duplicate.take();
                return None;
            }
            let (send, receive) = oneshot::channel();
            calls.insert(self.call_id, Some(send));
            receive
        };
        match receive.await {
            Ok(ack) if !ack.is_closed() => Some(ack),
            // The caller went away or a duplicate invalidated this listener.
            Ok(_) | Err(_) => None,
        }
    }
}

impl TurnCancellations {
    /// Revalidate the executor checked before the disk read. Consume the
    /// listener under the registry lock, but never wait for adoption there.
    pub(in crate::gateway) fn background(
        &self,
        tenant: &str,
        session: &str,
        token: &str,
        expected: &Arc<LiveProgress>,
        call_id: &str,
    ) -> Option<oneshot::Receiver<()>> {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let key = crate::isolation::turn_key(tenant, session, token);
        let (cancelled, progress) = state.active.get(&key)?;
        if *cancelled.borrow() || !Arc::ptr_eq(expected, progress) {
            return None;
        }
        let request = progress
            .bash_handoffs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(call_id)?
            .take()?;
        let (ack, confirmed) = oneshot::channel();
        // An already completed foreground command cannot be adopted.
        request.send(ack).is_ok().then_some(confirmed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::cancellation::with_live_progress;

    const SCOPE: &str = "owner::mobile::session_exec-a";

    #[tokio::test]
    #[expect(
        clippy::async_yields_async,
        reason = "the receiver is handed out of the join and awaited after the ack, so awaiting it inside would deadlock"
    )]
    async fn only_one_admitted_call_can_acknowledge_a_request() {
        let registry = Arc::new(TurnCancellations::default());
        let active = registry
            .register("owner", "session_exec-a", "turn")
            .unwrap();
        let progress = &active.progress;
        progress.bash_scope.set(SCOPE.into()).unwrap();
        let ask = |id| registry.background("owner", "session_exec-a", "turn", progress, id);
        assert!(LiveBashHandoff::capture(SCOPE, "cmd").is_none());
        with_live_progress(progress.clone(), async {
            let capture = |id| LiveBashHandoff::capture(SCOPE, id).unwrap();
            assert!(LiveBashHandoff::capture("owner::session_exec-a", "cmd").is_none());
            assert!(capture("outer").requested(SCOPE, "nested").await.is_none());
            let request = capture("cmd").requested(SCOPE, "cmd");
            assert!(ask("cmd").is_none());
            let (ack, mut confirmation) = tokio::join!(biased; request, async {
                assert!(ask("nested").is_none());
                let confirmed = ask("cmd").unwrap();
                assert!(ask("cmd").is_none());
                confirmed
            });
            let ack = ack.unwrap();
            assert_eq!(
                confirmation.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            );
            ack.send(()).unwrap();
            confirmation.await.unwrap();
            assert!(capture("cmd").requested(SCOPE, "cmd").await.is_none());

            let request = capture("finishing").requested(SCOPE, "finishing");
            let (ack, confirmation) =
                tokio::join!(biased; request, async { ask("finishing").unwrap() });
            drop(ack);
            assert!(confirmation.await.is_err());
        })
        .await;
    }

    #[tokio::test]
    async fn stopped_or_replaced_executors_are_not_live_targets() {
        let registry = Arc::new(TurnCancellations::default());
        let first = registry.register("a", "s", "t").unwrap();
        let stale = first.progress.clone();
        drop(first);
        let second = registry.register("a", "s", "t").unwrap();
        second.progress.bash_scope.set("a::s".into()).unwrap();
        let request = with_live_progress(second.progress.clone(), async {
            LiveBashHandoff::capture("a::s", "cmd").unwrap()
        })
        .await;
        let mut request = std::pin::pin!(request.requested("a::s", "cmd"));
        tokio::select! {
            biased;
            _ = &mut request => panic!("handoff should still be pending"),
            _ = async {} => {
                assert!(registry.background("a", "s", "t", &stale, "cmd").is_none());
                registry.cancel("a", "s", "t").unwrap();
                assert!(registry.background("a", "s", "t", &second.progress, "cmd").is_none());
            }
        }
    }
}
