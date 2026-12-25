//! Runtime-local ownership protects acceptance, execution and publication.
use super::InterruptSignal;
use crate::protocol::TurnIdentity;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use tokio::sync::{Mutex, OwnedMutexGuard};

#[derive(Default)]
struct TurnState {
    latest: u64,
    active: Option<TurnIdentity>,
    usage_recovery: Option<crate::protocol::UsageRecoveryCursor>,
}

/// Read-only runtime identity snapshot, available while the Agent is locked.
#[derive(Clone)]
pub(crate) struct TurnObserver {
    generation: Arc<str>,
    state: Arc<StdMutex<TurnState>>,
}

impl TurnObserver {
    pub(crate) fn runtime_generation(&self) -> &str {
        &self.generation
    }

    pub(crate) fn snapshot(&self) -> (u64, Option<TurnIdentity>) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (state.latest, state.active.clone())
    }

    #[cfg(test)]
    pub(crate) fn active(&self) -> Option<TurnIdentity> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active
            .clone()
    }

    #[cfg(test)]
    pub(crate) fn latest_turn_id(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .latest
    }
}

pub(super) struct TurnOwnership {
    gate: Arc<Mutex<()>>,
    observer: TurnObserver,
}

impl Default for TurnOwnership {
    fn default() -> Self {
        Self {
            gate: Arc::new(Mutex::new(())),
            observer: TurnObserver {
                generation: uuid::Uuid::new_v4().to_string().into(),
                state: Arc::new(StdMutex::new(TurnState::default())),
            },
        }
    }
}

struct Reservation {
    _guard: OwnedMutexGuard<()>,
    observer: TurnObserver,
    identity: TurnIdentity,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut state = self
            .observer
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.active.as_ref() == Some(&self.identity) {
            state.active = None;
        }
    }
}

/// Exclusive bookkeeping capability, deliberately not an execution capability.
pub(crate) struct RuntimeMutationLease {
    _guard: OwnedMutexGuard<()>,
}

/// Non-cloneable execution capability for exactly one runtime and turn.
pub(crate) struct TurnLease {
    reservation: Arc<Reservation>,
    pub(super) hosted: Option<crate::serverless_client::continuity::Permit>,
    interrupt_baseline: OnceLock<InterruptBaseline>,
    pub(crate) swarm_nudge: super::interrupts::SwarmNudge,
}

struct InterruptBaseline {
    epoch: u64,
    pending: bool,
}

/// A queue may outlive an aborted producer, but must drain before handoff.
pub(crate) struct TurnPublicationPin {
    _reservation: Arc<Reservation>,
}

impl TurnPublicationPin {
    pub(crate) fn usage_recovery_cursor(&self) -> Option<crate::protocol::UsageRecoveryCursor> {
        self._reservation
            .observer
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .usage_recovery
            .clone()
    }
}

impl std::fmt::Debug for TurnPublicationPin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("TurnPublicationPin")
            .field(&self._reservation.identity)
            .finish()
    }
}

impl TurnLease {
    pub(crate) fn identity(&self) -> &TurnIdentity {
        &self.reservation.identity
    }

    /// The first stream establishes the baseline for retries and follow-ups.
    /// ActiveTurnGuard clears the flag on exit, but not the fire epoch. A stop
    /// already pending on entry also belongs to this lease, not the next one.
    pub(crate) fn was_interrupted(&self, signal: &InterruptSignal) -> bool {
        let start = self.interrupt_baseline.get_or_init(|| InterruptBaseline {
            epoch: signal.epoch(),
            pending: signal.is_set(),
        });
        start.pending || signal.is_set() || signal.epoch() != start.epoch
    }

    pub(crate) fn publication_pin(&self) -> TurnPublicationPin {
        TurnPublicationPin {
            _reservation: Arc::clone(&self.reservation),
        }
    }
}

impl TurnOwnership {
    pub(super) fn record_usage_recovery(&self, cursor: crate::protocol::UsageRecoveryCursor) {
        let mut state = self
            .observer
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.active.is_some() {
            state.usage_recovery = Some(cursor);
        }
    }

    pub(super) fn observer(&self) -> TurnObserver {
        self.observer.clone()
    }

    pub(super) fn claim_mutation(&self) -> anyhow::Result<RuntimeMutationLease> {
        Ok(RuntimeMutationLease {
            _guard: Arc::clone(&self.gate)
                .try_lock_owned()
                .map_err(|_| anyhow::anyhow!("Already processing a message"))?,
        })
    }

    pub(super) fn claim(&self) -> anyhow::Result<TurnLease> {
        let guard = Arc::clone(&self.gate)
            .try_lock_owned()
            .map_err(|_| anyhow::anyhow!("Already processing a message"))?;
        let mut state = self
            .observer
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.latest = state
            .latest
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("Turn identity exhausted"))?;
        let identity = TurnIdentity {
            runtime_generation: self.observer.runtime_generation().to_owned(),
            turn_id: state.latest,
        };
        state.active = Some(identity.clone());
        state.usage_recovery = None;
        Ok(TurnLease {
            hosted: None,
            interrupt_baseline: OnceLock::new(),
            swarm_nudge: Default::default(),
            reservation: Arc::new(Reservation {
                _guard: guard,
                observer: self.observer.clone(),
                identity,
            }),
        })
    }

    pub(super) fn validate(&self, lease: &TurnLease) -> anyhow::Result<()> {
        anyhow::ensure!(
            Arc::ptr_eq(
                &self.gate,
                OwnedMutexGuard::mutex(&lease.reservation._guard)
            ),
            "Turn reservation belongs to another runtime"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ownership_is_exclusive_runtime_local_and_released_on_drop() {
        let runtime = TurnOwnership::default();
        let other = TurnOwnership::default();
        let observer = runtime.observer();
        let lease = runtime.claim().unwrap();
        let first = lease.identity().clone();
        assert_eq!(observer.active(), Some(first.clone()));
        assert!(runtime.claim().is_err());
        assert!(runtime.validate(&lease).is_ok());
        assert!(other.validate(&lease).is_err());
        let independent = other.claim().unwrap();
        assert_ne!(
            first.runtime_generation,
            independent.identity().runtime_generation
        );
        drop(lease);
        assert!(observer.active().is_none());
        let next = runtime.claim().unwrap();
        assert!(next.identity().turn_id > first.turn_id);
        assert_eq!(observer.latest_turn_id(), next.identity().turn_id);
        assert!(other.claim().is_err());
        drop(independent);
    }

    #[test]
    fn recovery_fence_is_turn_local_and_survives_publication_delay() {
        let runtime = TurnOwnership::default();
        let lease = runtime.claim().unwrap();
        let pin = lease.publication_pin();
        assert!(pin.usage_recovery_cursor().is_none());
        let denied = crate::provider::record_provider_rejection_for_account_label(
            "openai",
            Some("ownership-recovery-test"),
            "usage_limit_reached",
        )
        .unwrap();
        runtime.record_usage_recovery(denied.clone());
        crate::provider::record_provider_unavailable_for_account_label(
            "claude",
            Some("ownership-newer-test"),
            "usage_limit_reached",
        );
        assert!(crate::usage::usage_recovery_cursor().sequence > denied.sequence);
        assert_eq!(pin.usage_recovery_cursor(), Some(denied));
        drop(lease);
        assert!(runtime.claim().is_err());
        drop(pin);
        assert!(
            runtime
                .claim()
                .unwrap()
                .publication_pin()
                .usage_recovery_cursor()
                .is_none()
        );
    }

    #[test]
    fn stop_pending_at_stream_start_stays_with_that_lease() {
        let runtime = TurnOwnership::default();
        let signal = InterruptSignal::new();
        let lease = runtime.claim().unwrap();
        signal.fire();
        assert!(lease.was_interrupted(&signal));
        signal.reset();
        assert!(lease.was_interrupted(&signal));
        drop(lease);
        assert!(!runtime.claim().unwrap().was_interrupted(&signal));
    }

    #[test]
    fn mutation_excludes_execution_without_publishing_phantom_turn() {
        let runtime = TurnOwnership::default();
        let observer = runtime.observer();
        let mutation = runtime.claim_mutation().unwrap();
        assert!(runtime.claim().is_err());
        assert!(runtime.claim_mutation().is_err());
        assert_eq!(observer.snapshot(), (0, None));
        drop(mutation);
        let turn = runtime.claim().unwrap();
        assert_eq!(turn.identity().turn_id, 1);
        assert!(runtime.claim_mutation().is_err());
        drop(turn);
        let mutation = runtime.claim_mutation().unwrap();
        assert_eq!(observer.snapshot(), (1, None));
        drop(mutation);
        assert_eq!(runtime.claim().unwrap().identity().turn_id, 2);
    }

    #[tokio::test]
    async fn task_abort_releases_reservation() {
        let runtime = TurnOwnership::default();
        let lease = runtime.claim().unwrap();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let _lease = lease;
            ready_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        ready_rx.await.unwrap();
        assert!(runtime.claim().is_err());
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(runtime.claim().is_ok());
    }
}
