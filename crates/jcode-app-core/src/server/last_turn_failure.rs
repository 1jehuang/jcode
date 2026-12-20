//! Short-lived diagnostics only. Never use these entries for scheduling or replay.
use super::{Agent, HashMap, SessionManager};
use crate::agent::TurnLease;
use crate::protocol::{TurnIdentity, TurnStopReason};
use jcode_provider_core::recovery::{TurnStop, turn_stop_lowercase};
use std::time::{Duration, Instant};

const MAX_FAILURES: usize = 256;
const FAILURE_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::server) enum FailureCategory {
    Crash,
    OutcomeUnknown,
    NotReplayable,
    RetriesExhausted,
    RateLimited,
    AuthFailed,
    Timeout,
    StreamError,
    Failed,
}

impl FailureCategory {
    // Provider errors can quote credentials, request bodies or whole prompts.
    // Never retain even a truncated or redacted substring of the error.
    pub(in crate::server) fn classify(
        reason: TurnStopReason,
        error: &anyhow::Error,
    ) -> Option<Self> {
        if !matches!(reason, TurnStopReason::Failure | TurnStopReason::Crash) {
            return None;
        }
        let message = crate::util::format_error_chain(error).to_ascii_lowercase();
        let stream = error.downcast_ref::<jcode_agent_runtime::StreamError>();
        Some(match turn_stop_lowercase(&message) {
            Some(TurnStop::Cancelled) => return None,
            Some(TurnStop::Unknown) => Self::OutcomeUnknown,
            Some(TurnStop::CommittedWork) => Self::NotReplayable,
            Some(TurnStop::RetryBudget) => Self::RetriesExhausted,
            None if reason == TurnStopReason::Crash => Self::Crash,
            None if stream.is_some_and(|e| e.retry_after_secs.is_some()) => Self::RateLimited,
            None if crate::provider::error_looks_like_credential_failure(&message) => {
                Self::AuthFailed
            }
            None if message.contains("timeout") => Self::Timeout,
            None if stream.is_some() => Self::StreamError,
            None => Self::Failed,
        })
    }
}

pub(super) struct Record {
    tail_id: String,
    owner: TurnIdentity,
    at: Instant,
    category: FailureCategory,
}

impl SessionManager {
    fn lock_turn_failures(&self) -> std::sync::MutexGuard<'_, HashMap<String, Record>> {
        self.turn_failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(in crate::server) fn forget_turn_failure(&self, sid: &str, owner: Option<&TurnIdentity>) {
        let mut failures = self.lock_turn_failures();
        if owner.is_none_or(|id| failures.get(sid).is_some_and(|record| record.owner == *id)) {
            failures.remove(sid);
        }
    }

    pub(in crate::server) fn record_turn_failure(
        &self,
        sid: &str,
        agent: &Agent,
        lease: &TurnLease,
        category: FailureCategory,
    ) {
        let session = agent.session_for_split();
        if session.id != sid
            || agent.validate_server_turn(lease).is_err()
            || self
                .turn_observer(sid)
                .and_then(|observer| observer.snapshot().1)
                .as_ref()
                != Some(lease.identity())
        {
            return;
        }
        let Some(tail) = session.messages.last().filter(|tail| !tail.id.is_empty()) else {
            return;
        };
        // Serialize with cancellation: either see its epoch or let it remove
        // this exact record after signalling, even from another attachment.
        let mut failures = self.lock_turn_failures();
        if lease.was_interrupted(&agent.graceful_shutdown_signal()) {
            return;
        }
        Self::insert_turn_failure(
            &mut failures,
            sid,
            Record {
                tail_id: tail.id.clone(),
                owner: lease.identity().clone(),
                at: Instant::now(),
                category,
            },
        );
    }

    fn insert_turn_failure(failures: &mut HashMap<String, Record>, sid: &str, failure: Record) {
        failures.retain(|_, record| failure.at.duration_since(record.at) < FAILURE_TTL);
        if failures.len() >= MAX_FAILURES
            && !failures.contains_key(sid)
            && let Some(oldest) = failures
                .iter()
                .min_by_key(|(_, record)| record.at)
                .map(|(sid, _)| sid.clone())
        {
            failures.remove(&oldest);
        }
        failures.insert(sid.to_owned(), failure);
    }

    pub(in crate::server) fn last_turn_failure(
        &self,
        sid: &str,
        agent: &Agent,
    ) -> Option<serde_json::Value> {
        let session = agent.session_for_split();
        if session.id != sid {
            return None;
        }
        let mut failures = self.lock_turn_failures();
        let record = failures.get(sid)?;
        let age = record.at.elapsed();
        if age >= FAILURE_TTL
            || !session
                .messages
                .last()
                .is_some_and(|tail| tail.id == record.tail_id)
        {
            failures.remove(sid);
            return None;
        }
        let category = record.category;
        drop(failures);
        if agent.server_turn_observer().snapshot().1.is_some() {
            return None;
        }
        Some(serde_json::json!({ "category": category, "age_secs": age.as_secs() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_turn_failure_evicts_oldest_and_expires_without_refreshing() {
        let mut entries = HashMap::new();
        let start = Instant::now();
        let record = |at| Record {
            tail_id: "tail".into(),
            owner: TurnIdentity {
                runtime_generation: "runtime".into(),
                turn_id: 1,
            },
            at,
            category: FailureCategory::Failed,
        };
        for i in 0..=MAX_FAILURES {
            SessionManager::insert_turn_failure(
                &mut entries,
                &i.to_string(),
                record(start + Duration::from_millis(i as u64)),
            );
        }
        assert_eq!(entries.len(), MAX_FAILURES);
        assert!(!entries.contains_key("0"));
        SessionManager::insert_turn_failure(
            &mut entries,
            "new",
            record(start + FAILURE_TTL + Duration::from_secs(1)),
        );
        assert_eq!(entries.len(), 1);
        assert!(entries.contains_key("new"));
    }

    #[test]
    fn last_turn_failure_omits_hosted_cancel_and_keeps_only_a_category() {
        let classify = |error| FailureCategory::classify(TurnStopReason::Failure, &error);
        let cancelled =
            anyhow::anyhow!(jcode_provider_core::recovery::CANCELLED).context("timeout");
        assert!(
            FailureCategory::classify(TurnStopReason::Interrupted, &anyhow::anyhow!("timeout"))
                .is_none()
        );
        assert!(classify(cancelled).is_none());
        let error =
            jcode_agent_runtime::StreamError::new("Bearer secret prompt body".into(), Some(2));
        assert_eq!(serde_json::json!(classify(error.into())), "rate_limited");
    }
}
