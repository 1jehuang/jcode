//! Local, opt-in OpenAI project-key cap. Never send the admin credential or
//! the result to the daemon, and never use this estimate to route requests.

#[path = "openai_key_budget/api.rs"]
mod api;

use crate::provider_catalog::{load_api_key_from_env_or_config, load_env_value_from_env_or_config};
use chrono::{Datelike, Utc};
use sha2::{Digest, Sha256};
use std::task::Poll;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const REFRESH: Duration = Duration::from_secs(300);

struct Credentials {
    project_id: String,
    key_id: String,
    api_key: String,
    admin_key: String,
}

impl Credentials {
    fn load() -> Option<Self> {
        // This dedicated file is not the openai.env used by router transfers.
        // An existing /usage admin key by itself never opts into background reads.
        let setting = |name| load_env_value_from_env_or_config(name, "openai-admin.env");
        Some(Self {
            key_id: setting("JCODE_OPENAI_API_KEY_ID")?,
            project_id: setting("OPENAI_PROJECT_ID")?,
            api_key: load_api_key_from_env_or_config("OPENAI_API_KEY", "openai.env")?,
            admin_key: setting("OPENAI_ADMIN_API_KEY")?,
        })
    }

    fn scope(&self, now: chrono::DateTime<Utc>) -> Option<Scope> {
        let mut hash = Sha256::new();
        for field in [
            &self.project_id,
            &self.key_id,
            &self.api_key,
            &self.admin_key,
        ] {
            hash.update(field.as_bytes());
            hash.update([0]);
        }
        let first = now.date_naive().with_day(1)?;
        Some(Scope {
            fingerprint: hash.finalize().into(),
            month_start: first.and_time(chrono::NaiveTime::MIN).and_utc().timestamp(),
        })
    }
}

/// The inventory retains only a process-local fingerprint, never a credential.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Scope {
    fingerprint: [u8; 32],
    month_start: i64,
}

impl Scope {
    /// Called only by the local inventory worker.
    pub(super) fn configured() -> Option<Self> {
        if cfg!(test) || crate::tui::is_ssh_remote() {
            return None;
        }
        Credentials::load()?.scope(Utc::now())
    }

    async fn fetch(self) -> Option<f64> {
        let Ok(Some(credentials)) = tokio::task::spawn_blocking(Credentials::load).await else {
            return None;
        };
        if credentials.scope(Utc::now())? != self {
            return None;
        }
        api::fetch(
            &credentials.project_id,
            &credentials.key_id,
            &credentials.api_key,
            &credentials.admin_key,
            self.month_start,
        )
        .await
    }
}

#[derive(Default)]
pub(super) struct Monitor {
    last_attempt: Option<Instant>,
    pending: Option<oneshot::Receiver<Option<f64>>>,
}

impl Monitor {
    /// A completed failure clears the previous estimate, not a pending refresh.
    pub(super) fn poll(&mut self, scope: Scope) -> Poll<Option<f64>> {
        if let Some(rx) = &mut self.pending {
            let result = match rx.try_recv() {
                Ok(value) => value,
                Err(oneshot::error::TryRecvError::Empty) => return Poll::Pending,
                Err(oneshot::error::TryRecvError::Closed) => None,
            };
            self.pending = None;
            return Poll::Ready(result);
        }
        if self.last_attempt.is_none_or(|at| at.elapsed() >= REFRESH) {
            let (mut tx, rx) = oneshot::channel();
            self.pending = Some(rx);
            self.last_attempt = Some(Instant::now());
            tokio::spawn(async move {
                tokio::select! {
                    _ = tx.closed() => {},
                    result = scope.fetch() => {
                        if tx.send(result).is_err() {
                            crate::logging::debug("Discarded budget update for a retired account monitor");
                        }
                    }
                }
            });
        }
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Inventory, InventoryCache};
    use super::*;

    fn scope(api_key: &str, date: &str) -> Scope {
        Credentials {
            project_id: "proj_example".into(),
            key_id: "key_example".into(),
            api_key: api_key.into(),
            admin_key: "admin-fixture".into(),
        }
        .scope(date.parse().unwrap())
        .unwrap()
    }

    fn inventory(scope: Scope) -> Inventory {
        Inventory {
            openai_key: Some(scope),
            ..Default::default()
        }
    }

    #[test]
    fn refresh_does_not_flicker_or_keep_failed_estimates() {
        let key = scope("a", "2026-12-17T00:00:00Z");
        let mut cache = InventoryCache::default();
        cache.replace_inventory(inventory(key));
        let old_frame = cache.snapshot();
        for amount in [Some(2.50), Some(0.0), None] {
            let (tx, rx) = oneshot::channel();
            cache.budget.pending = Some(rx);
            cache.budget.last_attempt = Some(Instant::now());
            assert!(!cache.poll_budget(key));
            tx.send(amount).unwrap();
            assert!(cache.poll_budget(key));
            assert!(!cache.replace_inventory(inventory(key)));
            assert_eq!(cache.snapshot().openai_remaining_usd, amount);
            assert!(!cache.poll_budget(key));
            assert!(cache.budget.pending.is_none());
        }
        assert_eq!(old_frame.openai_remaining_usd, None);
    }

    #[test]
    fn changes_of_key_or_utc_month_drop_results_and_cancel_refresh() {
        let key = scope("a", "2026-12-31T23:59:59Z");
        assert_eq!(
            key.month_start,
            "2026-12-01T00:00:00Z"
                .parse::<chrono::DateTime<Utc>>()
                .unwrap()
                .timestamp()
        );
        for next in [
            Some(scope("a", "2027-01-01T00:00:00Z")),
            Some(scope("b", "2026-12-31T23:59:59Z")),
            None,
        ] {
            let mut cache = InventoryCache::default();
            cache.replace_inventory(inventory(key));
            let (tx, rx) = oneshot::channel();
            cache.budget.pending = Some(rx);
            tx.send(Some(10.0)).unwrap();
            assert!(cache.poll_budget(key));
            let (tx, rx) = oneshot::channel();
            cache.budget.pending = Some(rx);
            assert!(cache.replace_inventory(next.map(inventory).unwrap_or_default()));
            assert!(tx.is_closed());
            assert!(cache.budget_cleared);
            assert_eq!(cache.snapshot().openai_remaining_usd, None);
        }
    }
}
