//! Refresh live catalogs even when a session stays attached for days.

use crate::bus::Bus;
use crate::provider::Provider;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Duration;

const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);
const REFRESH_TIMEOUT: Duration = Duration::from_secs(2 * 60);

fn configured_refresh_interval() -> Option<Duration> {
    let mins = crate::config::config()
        .provider
        .model_catalog_refresh_interval_minutes;
    if mins == 0 {
        None
    } else {
        Some(Duration::from_secs(mins.saturating_mul(60)))
    }
}

// Pointer identity keeps separate accounts/endpoints independent while repeated
// attaches to the same runtime cannot create duplicate polling loops.
static WATCHED: LazyLock<Mutex<HashMap<usize, Weak<dyn Provider>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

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
    refresh_periodically_with_config(provider, configured_refresh_interval).await;
}

async fn refresh_periodically_with_config(
    provider: Weak<dyn Provider>,
    mut interval_source: impl FnMut() -> Option<Duration>,
) {
    let mut current_interval = match interval_source() {
        Some(interval) if !interval.is_zero() => interval,
        _ => return,
    };
    // Attach-time prefetch handles the initial load. Do not immediately issue
    // another full fanout or turn missed ticks after suspend into a request burst.
    loop {
        tokio::time::sleep(current_interval).await;
        // Check provider liveness before config state so dropped providers never
        // leak background tasks if polling is later disabled at runtime.
        let Some(provider) = provider.upgrade() else {
            break;
        };
        let Some(next_interval) = interval_source().filter(|d| !d.is_zero()) else {
            continue;
        };
        current_interval = next_interval;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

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
    async fn periodic_model_refresh_runs_on_configured_interval_and_deduplicates_attaches() {
        let probe = Arc::new(Probe {
            calls: AtomicUsize::new(0),
            hangs: false,
        });
        let provider: Arc<dyn Provider> = probe.clone();
        assert!(ensure_periodic_refresh(&provider));
        assert!(!ensure_periodic_refresh(&provider));

        let isolated_probe = Arc::new(Probe {
            calls: AtomicUsize::new(0),
            hangs: false,
        });
        let isolated_provider: Arc<dyn Provider> = isolated_probe.clone();
        let interval = Duration::from_secs(30 * 60);
        let task = tokio::spawn(refresh_periodically_with_config(
            Arc::downgrade(&isolated_provider),
            move || Some(interval),
        ));
        tokio::task::yield_now().await;
        assert_eq!(isolated_probe.calls.load(Ordering::SeqCst), 0);
        for expected in 1..=2 {
            tokio::time::advance(interval).await;
            tokio::task::yield_now().await;
            assert_eq!(isolated_probe.calls.load(Ordering::SeqCst), expected);
        }
        // Repeated failures do not kill the timer, and the timer does not keep
        // a closed session/provider alive just to poll its catalog.
        let weak = Arc::downgrade(&isolated_provider);
        drop(isolated_provider);
        drop(isolated_probe);
        assert_eq!(weak.strong_count(), 0);
        tokio::time::advance(interval).await;
        tokio::task::yield_now().await;
        assert!(task.is_finished());
    }

    #[tokio::test(start_paused = true)]
    async fn periodic_model_refresh_exits_when_disabled_or_provider_dropped_and_applies_interval_changes()
     {
        // Disabled from the start exits immediately with zero calls.
        let disabled_probe = Arc::new(Probe {
            calls: AtomicUsize::new(0),
            hangs: false,
        });
        let disabled_provider: Arc<dyn Provider> = disabled_probe.clone();
        refresh_periodically_with_config(Arc::downgrade(&disabled_provider), || None).await;
        assert_eq!(disabled_probe.calls.load(Ordering::SeqCst), 0);

        // Runtime interval change updates the sleep duration, and disabling at runtime
        // still exits cleanly once the provider is dropped.
        let dynamic_probe = Arc::new(Probe {
            calls: AtomicUsize::new(0),
            hangs: false,
        });
        let dynamic_provider: Arc<dyn Provider> = dynamic_probe.clone();
        let configured = Arc::new(Mutex::new(Some(Duration::from_secs(600))));
        let configured_reader = Arc::clone(&configured);
        let task = tokio::spawn(refresh_periodically_with_config(
            Arc::downgrade(&dynamic_provider),
            move || *configured_reader.lock().unwrap(),
        ));
        tokio::task::yield_now().await;
        *configured.lock().unwrap() = Some(Duration::from_secs(60));
        tokio::time::advance(Duration::from_secs(600)).await;
        tokio::task::yield_now().await;
        assert_eq!(dynamic_probe.calls.load(Ordering::SeqCst), 1);
        tokio::time::advance(Duration::from_secs(60)).await;
        tokio::task::yield_now().await;
        assert_eq!(dynamic_probe.calls.load(Ordering::SeqCst), 2);
        *configured.lock().unwrap() = None;
        drop(dynamic_provider);
        drop(dynamic_probe);
        tokio::time::advance(Duration::from_secs(60)).await;
        tokio::task::yield_now().await;
        assert!(task.is_finished());
    }

    #[tokio::test(start_paused = true)]
    async fn periodic_model_refresh_recovers_from_a_hung_catalog_request() {
        let probe = Arc::new(Probe {
            calls: AtomicUsize::new(0),
            hangs: true,
        });
        let provider: Arc<dyn Provider> = probe.clone();
        let interval = Duration::from_secs(30 * 60);
        let task = tokio::spawn(refresh_periodically_with_config(
            Arc::downgrade(&provider),
            move || Some(interval),
        ));
        tokio::task::yield_now().await;
        tokio::time::advance(interval).await;
        tokio::task::yield_now().await;
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
        tokio::time::advance(REFRESH_TIMEOUT).await;
        tokio::task::yield_now().await;
        tokio::time::advance(interval).await;
        tokio::task::yield_now().await;
        assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
        task.abort();
    }
}
