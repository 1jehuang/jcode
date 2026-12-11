//! Refresh live catalogs even when a session stays attached for days.

use crate::agent::Agent;
use crate::bus::Bus;
use crate::provider::Provider;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex as StdMutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const REFRESH_INTERVAL: Duration = Duration::from_secs(30 * 60);
const REFRESH_TIMEOUT: Duration = Duration::from_secs(2 * 60);

// Pointer identity keeps separate accounts/endpoints independent while repeated
// attaches to the same runtime cannot create duplicate polling loops.
static WATCHED: LazyLock<StdMutex<HashMap<usize, Weak<dyn Provider>>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

pub(super) fn ensure_periodic_refresh(provider: &Arc<dyn Provider>) -> bool {
    let key = Arc::as_ptr(provider) as *const () as usize;
    let weak = Arc::downgrade(provider);
    {
        let mut watched = WATCHED.lock().unwrap_or_else(|error| error.into_inner());
        watched.retain(|_, provider| provider.strong_count() > 0);
        if watched.contains_key(&key) {
            return false;
        }
        watched.insert(key, weak.clone());
    }
    tokio::spawn(async move {
        refresh_periodically(weak.clone()).await;
        let mut watched = WATCHED.lock().unwrap_or_else(|error| error.into_inner());
        // An allocator may reuse an expired provider's address before its old
        // timer wakes. Never remove a new runtime's registration in that case.
        if watched
            .get(&key)
            .is_some_and(|entry| Weak::ptr_eq(entry, &weak))
        {
            watched.remove(&key);
        }
    });
    true
}

async fn refresh_periodically(provider: Weak<dyn Provider>) {
    // Attach-time prefetch handles the initial load. Do not immediately issue
    // another full fanout or turn missed ticks after suspend into a request burst.
    let mut ticks = tokio::time::interval_at(
        tokio::time::Instant::now() + REFRESH_INTERVAL,
        REFRESH_INTERVAL,
    );
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        let Some(provider) = provider.upgrade() else {
            break;
        };
        let result = tokio::time::timeout(REFRESH_TIMEOUT, provider.refresh_model_catalog()).await;
        match result {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => crate::logging::debug(&format!(
                "Periodic {} model catalog refresh failed: {error}",
                provider.name()
            )),
            Err(_) => crate::logging::debug(&format!(
                "Periodic {} model catalog refresh timed out",
                provider.name()
            )),
        }
        // Fanout may have refreshed some endpoints before another failed or
        // timed out. Publish partial discoveries as well as complete success.
        Bus::global().publish_models_updated();
    }
}

const ATTACH_MODEL_PREFETCH_DEBOUNCE_SECS: u64 = 15;

static LAST_ATTACH_MODEL_PREFETCH: LazyLock<StdMutex<HashMap<String, Instant>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

fn should_debounce_attach_model_prefetch(provider_name: &str) -> bool {
    let Ok(mut guard) = LAST_ATTACH_MODEL_PREFETCH.lock() else {
        return false;
    };

    let now = Instant::now();
    if let Some(last_run) = guard.get(provider_name)
        && now.duration_since(*last_run) < Duration::from_secs(ATTACH_MODEL_PREFETCH_DEBOUNCE_SECS)
    {
        return true;
    }

    guard.insert(provider_name.to_string(), now);
    false
}

pub(super) fn spawn_model_prefetch_update(provider: Arc<dyn Provider>, agent: Arc<Mutex<Agent>>) {
    ensure_periodic_refresh(&provider);
    let agent = Arc::downgrade(&agent);
    tokio::spawn(async move {
        let (provider_name, initial_models) = {
            let Some(agent) = agent.upgrade() else {
                return;
            };
            let agent_guard = agent.lock().await;
            (
                agent_guard.provider_name(),
                agent_guard.available_models_display(),
            )
        };

        let needs_capability_refresh = provider.model_capabilities_need_refresh();
        // Nonempty names may be built-in fallbacks, not a discovered catalog.
        // Let each provider apply its own freshness policy rather than making
        // static defaults permanently suppress discovery for the whole picker.

        if should_debounce_attach_model_prefetch(&provider_name) {
            crate::logging::info(&format!(
                "Skipping attach-time model prefetch for {} because a recent refresh already ran",
                provider_name
            ));
            return;
        }

        if let Err(error) = provider.prefetch_models().await {
            crate::logging::debug(&format!(
                "Attach-time model prefetch failed for {provider_name}: {error}"
            ));
            // A unified provider can fail after other runtimes refreshed.
            // Publish those successful discoveries rather than hiding them.
        }

        let refreshed = if let Some(agent) = agent.upgrade() {
            let agent_guard = agent.lock().await;
            (
                agent_guard.available_models_display(),
                agent_guard.model_routes(),
            )
        } else {
            Bus::global().publish_models_updated();
            return;
        };

        if !needs_capability_refresh && refreshed.0 == initial_models && refreshed.1.is_empty() {
            return;
        }

        Bus::global().publish_models_updated();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct BlockedPrefetch {
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl Provider for BlockedPrefetch {
        async fn complete(
            &self,
            _: &[crate::message::Message],
            _: &[crate::message::ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> anyhow::Result<crate::provider::EventStream> {
            unreachable!("discovery ownership check must not send a prompt")
        }
        fn name(&self) -> &str {
            "blocked-resume-discovery"
        }
        fn fork(&self) -> Arc<dyn Provider> {
            unreachable!()
        }
        fn model_capabilities_need_refresh(&self) -> bool {
            true
        }
        async fn prefetch_models(&self) -> anyhow::Result<()> {
            self.started.notify_one();
            self.release.notified().await;
            Ok(())
        }
    }

    #[tokio::test]
    #[expect(clippy::await_holding_lock, reason = "env lock spans the test")]
    async fn auth_never_again_catalog_prefetch_does_not_keep_retired_session_owned() {
        let _lock = crate::storage::lock_test_env();
        let root = tempfile::tempdir().unwrap();
        let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", root.path());
        crate::bus::reset_models_updated_publish_state_for_tests();
        let provider = Arc::new(BlockedPrefetch {
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let owner = Arc::new(tokio::sync::Mutex::new(crate::agent::Agent::new(
            provider.clone(),
            crate::tool::Registry::empty(),
        )));
        let sid = owner.lock().await.session_id().to_string();
        let manager = crate::server::session_manager::SessionManager::new();
        manager
            .register_new(sid.clone(), owner.clone())
            .await
            .unwrap();
        let mut events = Bus::global().subscribe();
        super::super::client_state::spawn_model_prefetch_update(provider.clone(), owner.clone());
        tokio::time::timeout(Duration::from_secs(2), provider.started.notified())
            .await
            .unwrap();
        assert!(
            manager.reserve(&sid).await.ensure_vacant().is_err(),
            "active owner must remain protected"
        );
        drop(manager.remove(&sid).await);
        assert!(
            manager.reserve(&sid).await.ensure_vacant().is_err(),
            "a retained runtime must remain protected"
        );
        drop(owner);
        assert!(
            manager.reserve(&sid).await.ensure_vacant().is_ok(),
            "read-only catalog I/O must not prevent restoring the retired session"
        );
        provider.release.notify_one();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !matches!(
                events.recv().await.unwrap(),
                crate::bus::BusEvent::ModelsUpdated
            ) {}
        })
        .await
        .expect("discovery must still publish after its original session closes");
    }

    struct Probe {
        calls: AtomicUsize,
        hangs: bool,
    }

    #[async_trait::async_trait]
    impl Provider for Probe {
        async fn complete(
            &self,
            _: &[crate::message::Message],
            _: &[crate::message::ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> anyhow::Result<crate::provider::EventStream> {
            unreachable!("model discovery must not send a chat prompt")
        }
        fn name(&self) -> &str {
            "periodic-discovery-probe"
        }
        fn model(&self) -> String {
            "offline-fallback".into()
        }
        fn fork(&self) -> Arc<dyn Provider> {
            unreachable!()
        }
        async fn prefetch_models(&self) -> anyhow::Result<()> {
            panic!("periodic refresh must bypass fresh prefetch caches")
        }
        async fn refresh_model_catalog(
            &self,
        ) -> anyhow::Result<jcode_provider_core::ModelCatalogRefreshSummary> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.hangs {
                std::future::pending::<()>().await;
            }
            anyhow::bail!("temporary catalog outage")
        }
    }

    #[tokio::test(start_paused = true)]
    async fn periodic_model_refresh_runs_every_half_hour_and_deduplicates_attaches() {
        let probe = Arc::new(Probe {
            calls: AtomicUsize::new(0),
            hangs: false,
        });
        let provider: Arc<dyn Provider> = probe.clone();
        assert!(ensure_periodic_refresh(&provider));
        assert!(!ensure_periodic_refresh(&provider));
        tokio::task::yield_now().await;
        assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
        for expected in 1..=2 {
            tokio::time::advance(REFRESH_INTERVAL).await;
            tokio::task::yield_now().await;
            assert_eq!(probe.calls.load(Ordering::SeqCst), expected);
        }
        // Repeated failures do not kill the timer, and the timer does not keep
        // a closed session/provider alive just to poll its catalog.
        let weak = Arc::downgrade(&provider);
        drop(provider);
        drop(probe);
        assert_eq!(weak.strong_count(), 0);
        tokio::time::advance(REFRESH_INTERVAL).await;
        tokio::task::yield_now().await;
    }

    #[tokio::test(start_paused = true)]
    async fn periodic_model_refresh_recovers_from_a_hung_catalog_request() {
        let probe = Arc::new(Probe {
            calls: AtomicUsize::new(0),
            hangs: true,
        });
        let provider: Arc<dyn Provider> = probe.clone();
        let task = tokio::spawn(refresh_periodically(Arc::downgrade(&provider)));
        tokio::task::yield_now().await;
        tokio::time::advance(REFRESH_INTERVAL).await;
        tokio::task::yield_now().await;
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
        tokio::time::advance(REFRESH_TIMEOUT).await;
        tokio::task::yield_now().await;
        tokio::time::advance(REFRESH_INTERVAL).await;
        tokio::task::yield_now().await;
        assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
        task.abort();
    }
}
