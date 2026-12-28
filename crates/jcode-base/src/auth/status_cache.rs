use super::*;

impl AuthStatus {
    /// Presence may use a recent result, but must never start or wait for an
    /// auth probe. Both full and fast probes populate the fast cache.
    pub(crate) fn try_cached() -> Option<Self> {
        let home = auth_cache_home_key();
        let Ok(cache) = AUTH_STATUS_FAST_CACHE.try_read() else {
            return None;
        };
        let (status, when, cached_home) = cache.as_ref()?;
        (*cached_home == home && when.elapsed().as_secs() < AUTH_STATUS_FAST_CACHE_TTL_SECS)
            .then(|| status.clone())
    }

    /// Check all authentication sources and return their status.
    /// Results are cached for 30 seconds to avoid expensive PATH scanning on every frame.
    pub fn check() -> Self {
        let home_key = auth_cache_home_key();
        if let Ok(cache) = AUTH_STATUS_CACHE.read()
            && let Some((ref status, ref when, ref cached_home)) = *cache
            && when.elapsed().as_secs() < AUTH_STATUS_CACHE_TTL_SECS
            && *cached_home == home_key
        {
            return status.clone();
        }

        let status = Self::check_uncached();

        if let Ok(mut cache) = AUTH_STATUS_CACHE.write() {
            *cache = Some((status.clone(), Instant::now(), home_key.clone()));
        }
        if let Ok(mut cache) = AUTH_STATUS_FAST_CACHE.write() {
            *cache = Some((status.clone(), Instant::now(), home_key));
        }

        status
    }

    /// Fast auth snapshot for interactive UI surfaces like `/account`.
    ///
    /// Prefers a recent full probe, and otherwise falls back to a cheap
    /// local-files/env-only probe that avoids subprocesses such as
    /// `cursor-agent status` or `sqlite3` lookups. Do not reuse the full cache
    /// forever: external credential files may be deleted or replaced while the
    /// process is running.
    pub fn check_fast() -> Self {
        let home_key = auth_cache_home_key();
        if let Ok(cache) = AUTH_STATUS_CACHE.read()
            && let Some((ref status, ref when, ref cached_home)) = *cache
            && when.elapsed().as_secs() < AUTH_STATUS_CACHE_TTL_SECS
            && *cached_home == home_key
        {
            return status.clone();
        }

        if let Ok(cache) = AUTH_STATUS_FAST_CACHE.read()
            && let Some((ref status, ref when, ref cached_home)) = *cache
            && when.elapsed().as_secs() < AUTH_STATUS_FAST_CACHE_TTL_SECS
            && *cached_home == home_key
        {
            return status.clone();
        }

        // Single-flight: a startup prewarm (see `prewarm_fast_in_background`)
        // may already be probing. Wait for it and reuse its snapshot instead of
        // running a second identical probe in parallel on the frame thread.
        static PROBE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _probe_guard = PROBE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Ok(cache) = AUTH_STATUS_FAST_CACHE.read()
            && let Some((ref status, ref when, ref cached_home)) = *cache
            && when.elapsed().as_secs() < AUTH_STATUS_FAST_CACHE_TTL_SECS
            && *cached_home == home_key
        {
            return status.clone();
        }

        let status = Self::check_uncached_fast();
        if let Ok(mut cache) = AUTH_STATUS_FAST_CACHE.write() {
            *cache = Some((status.clone(), Instant::now(), home_key));
        }

        status
    }
}

#[cfg(test)]
#[path = "status_cache_tests.rs"]
mod tests;
