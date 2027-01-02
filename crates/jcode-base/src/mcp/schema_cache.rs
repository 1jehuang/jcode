//! Disk cache of MCP tool schemas (`~/.jcode/mcp-schema-cache.json`).
//!
//! MCP servers connect on a background task and only expose their tool
//! schemas after a JSON-RPC `initialize` + `tools/list` round-trip. That means
//! a freshly spawned session cannot advertise any `mcp__*` tools until those
//! handshakes finish, forcing either a blocking startup or a late tool-snapshot
//! rebuild (an intentional provider prompt-cache miss; see #206).
//!
//! This cache lets us *advertise* a server's tools immediately at spawn using
//! the schemas observed the last time the server connected, so the very first
//! locked tool snapshot already contains them — zero cache miss in the common
//! case. The live connection still happens lazily/in the background, and the
//! actual `tools/call` waits for it (connect-on-first-call). After a real
//! connection completes we reconcile the live schemas back into this cache.
//!
//! Correctness guards:
//! - Each server's cached entry is keyed by a fingerprint of its *config*
//!   (command + args + env + transport + URL + headers + shared). If the config
//!   changes, the fingerprint changes and the stale entry is ignored, so we
//!   never advertise tools for a server that has been reconfigured.
//! - The cache is a hint, not truth. On a real connection we replace the entry
//!   with the live schemas; if they drift, the tool registry reconciles and the
//!   one-shot late-registration rebuild (#206) surfaces the corrected set.

use super::protocol::{McpServerConfig, McpToolDef};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

const CACHE_FILE: &str = "mcp-schema-cache.json";
const CACHE_VERSION: u32 = 1;
const REFRESH_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// A wedged peer (stuck writer, stale NFS handle) must never pin a runtime
/// thread; give up on the cache update instead of waiting forever.
#[cfg(not(test))]
const WRITER_LOCK_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(test)]
const WRITER_LOCK_TIMEOUT: Duration = Duration::from_millis(200);
const WRITER_LOCK_POLL: Duration = Duration::from_millis(20);

/// Catalogs this process already reported, so a reload storm does not clone,
/// compare, and rewrite the whole cache hundreds of times (~30ms CPU each).
static SEEN: std::sync::LazyLock<std::sync::Mutex<BTreeMap<String, u64>>> =
    std::sync::LazyLock::new(Default::default);

/// One server's cached tool schemas plus the config fingerprint they were
/// observed under.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedServerSchemas {
    /// Fingerprint of the `McpServerConfig` these schemas were captured under.
    pub fingerprint: String,
    /// Tool definitions exactly as returned by the server's `tools/list`.
    pub tools: Vec<McpToolDef>,
    /// A different server rewriting the file must not postpone this refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verified_at: Option<SystemTime>,
}

/// On-disk representation of the whole cache.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpSchemaCache {
    version: u32,
    /// server name -> cached schemas
    #[serde(with = "shared_servers")]
    servers: Arc<BTreeMap<String, Arc<CachedServerSchemas>>>,
}

// Keep the wire representation independent of serde's optional `rc` feature.
// Snapshot clones share both the map and schemas. A changed map copies only
// names and Arc handles, never the unchanged servers' potentially large JSON.
mod shared_servers {
    use super::*;
    use serde::ser::SerializeMap;

    pub fn serialize<S: serde::Serializer>(
        servers: &Arc<BTreeMap<String, Arc<CachedServerSchemas>>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(servers.len()))?;
        for (name, entry) in servers.iter() {
            map.serialize_entry(name, entry.as_ref())?;
        }
        map.end()
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Arc<BTreeMap<String, Arc<CachedServerSchemas>>>, D::Error> {
        let servers = BTreeMap::<String, CachedServerSchemas>::deserialize(deserializer)?;
        Ok(Arc::new(
            servers.into_iter().map(|(k, v)| (k, Arc::new(v))).collect(),
        ))
    }
}

impl Default for McpSchemaCache {
    fn default() -> Self {
        Self {
            version: CACHE_VERSION,
            servers: Arc::new(BTreeMap::new()),
        }
    }
}

/// Stable fingerprint of a server's launch configuration. Two configs that
/// would spawn/connect the same server (and therefore expose the same tools)
/// produce the same fingerprint; any meaningful change invalidates the cache.
pub fn fingerprint_config(config: &McpServerConfig) -> String {
    use std::collections::BTreeMap as SortedMap;
    use std::hash::{Hash, Hasher};

    // Use a deterministic hash over normalized fields. env is sorted so map
    // ordering does not affect the fingerprint.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    config.command.hash(&mut hasher);
    for arg in &config.args {
        arg.hash(&mut hasher);
        // Separator so ["a","b"] and ["ab"] differ.
        0u8.hash(&mut hasher);
    }
    let sorted_env: SortedMap<&String, &String> = config.env.iter().collect();
    for (k, v) in sorted_env {
        k.hash(&mut hasher);
        v.hash(&mut hasher);
        0u8.hash(&mut hasher);
    }
    config.transport.hash(&mut hasher);
    config.url.hash(&mut hasher);
    let sorted_headers: SortedMap<&String, &String> = config.headers.iter().collect();
    for (k, v) in sorted_headers {
        k.hash(&mut hasher);
        v.hash(&mut hasher);
        0u8.hash(&mut hasher);
    }
    config.shared.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn cache_path() -> Option<PathBuf> {
    crate::storage::jcode_dir().ok().map(|d| d.join(CACHE_FILE))
}

// Hold this only across a local read/merge/atomic rename. Discovery and tool
// calls must never wait behind another server's subprocess handshake here.
// Under a wedged peer the poll below can sit on `WRITER_LOCK_TIMEOUT`, so
// runtime callers reach it through `sync_server_async`/`prune_async`, which
// move this wait onto the blocking pool instead of pinning a tokio worker.
fn writer_lock() -> std::io::Result<std::fs::File> {
    let path = cache_path().ok_or_else(|| std::io::Error::other("no Jcode home"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let lock_path = path.with_extension("lock");
    let file = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)?;
    // `lock()` here would block its runtime thread forever if a peer wedged
    // while holding the lock file, so poll `try_lock` under a deadline. The
    // lock is uncontended in the common case and returns immediately.
    let deadline = Instant::now() + WRITER_LOCK_TIMEOUT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(WRITER_LOCK_POLL);
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!(
                        "still held after {:?}: {}",
                        WRITER_LOCK_TIMEOUT,
                        lock_path.display()
                    ),
                ));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// Hash of a reported catalog (config + every tool schema). The expensive
/// half of the memo digest; computed once per report, outside any lock.
fn catalog_digest(config: &McpServerConfig, tools: &[McpToolDef]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    fingerprint_config(config).hash(&mut hasher);
    for tool in tools {
        tool.name.hash(&mut hasher);
        tool.description.hash(&mut hasher);
        tool.input_schema.to_string().hash(&mut hasher);
    }
    hasher.finish()
}

/// Fold the cache file's identity onto a catalog digest, so an external edit
/// (another process, a manual reset) is never masked by the in-process memo.
fn with_file_stamp(catalog: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    catalog.hash(&mut hasher);
    if let Some(path) = cache_path()
        && let Ok(meta) = std::fs::metadata(&path)
    {
        path.hash(&mut hasher);
        meta.len().hash(&mut hasher);
        meta.modified().ok().hash(&mut hasher);
    }
    hasher.finish()
}

/// True when this process already reported the identical catalog under the
/// same config. Only the map lookup runs under the SEEN lock; hashing and
/// `can_defer`'s file read stay outside it.
fn memo_covers(server: &str, config: &McpServerConfig, catalog: u64) -> bool {
    let digest = with_file_stamp(catalog);
    SEEN.lock()
        .is_ok_and(|seen| seen.get(server) == Some(&digest))
        && (!config.shared
            || !config.is_stdio()
            || McpSchemaCache::load().can_defer(server, config))
}

impl McpSchemaCache {
    /// Load the cache from disk, or return an empty cache on any error or if it
    /// does not exist yet (cold start).
    pub fn load() -> Self {
        let Some(path) = cache_path() else {
            return Self::default();
        };
        // Every session parses this (~1MB) file at spawn and again after each
        // of its MCP connections, so a reload storm parsed it hundreds of times.
        // Reuse the parsed copy while the file is unchanged.
        type Memo = Option<(PathBuf, std::time::SystemTime, u64, McpSchemaCache)>;
        static MEMO: std::sync::LazyLock<std::sync::Mutex<Memo>> =
            std::sync::LazyLock::new(Default::default);
        let stamp = std::fs::metadata(&path)
            .ok()
            .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
        if let Some((mtime, len)) = stamp
            && let Ok(memo) = MEMO.lock()
            && let Some((memo_path, memo_mtime, memo_len, cache)) = memo.as_ref()
            && *memo_path == path
            && *memo_mtime == mtime
            && *memo_len == len
        {
            return cache.clone();
        }
        let loaded = Self::load_uncached(&path);
        if let Some((mtime, len)) = stamp
            && let Ok(mut memo) = MEMO.lock()
        {
            *memo = Some((path, mtime, len, loaded.clone()));
        }
        loaded
    }

    fn load_uncached(path: &std::path::Path) -> Self {
        let Ok(content) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&content) {
            Ok(cache) if cache.version == CACHE_VERSION => cache,
            // Version mismatch or parse error: ignore and start fresh.
            _ => Self::default(),
        }
    }

    /// Return cached tools for `server` only if the cached fingerprint matches
    /// the current config. A mismatch means the server was reconfigured, so the
    /// stale schemas must not be advertised.
    pub fn tools_for(&self, server: &str, config: &McpServerConfig) -> Option<&[McpToolDef]> {
        let entry = self.servers.get(server)?;
        if entry.fingerprint == fingerprint_config(config) {
            Some(&entry.tools)
        } else {
            None
        }
    }

    /// Only shared local processes can skip startup. Stateful helpers keep
    /// their per-session lifecycle and remote catalogs still reconcile live.
    pub fn can_defer(&self, server: &str, config: &McpServerConfig) -> bool {
        config.shared
            && config.is_stdio()
            && self.tools_for(server, config).is_some()
            && self.recently_verified(server)
    }

    fn recently_verified(&self, server: &str) -> bool {
        self.servers
            .get(server)
            .and_then(|s| s.verified_at)
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age < REFRESH_AFTER)
    }

    pub fn prune(configured: &[String]) {
        if Self::load()
            .servers
            .keys()
            .all(|name| configured.contains(name))
        {
            return;
        }
        let Ok(_lock) = writer_lock() else {
            return;
        };
        let mut cache = Self::load();
        if cache.retain_servers(configured) {
            cache.save();
        }
    }

    /// Runtime twin of [`Self::prune`]: the writer-lock wait runs on the
    /// blocking pool, so a wedged peer cannot pin a tokio worker thread.
    pub async fn prune_async(configured: Vec<String>) {
        if let Err(error) = tokio::task::spawn_blocking(move || Self::prune(&configured)).await {
            crate::logging::warn(&format!("MCP: schema cache prune task failed: {error}"));
        }
    }

    /// Persist `tools` for `server` unless this process already recorded the
    /// identical catalog under the same config. Each session reports every
    /// shared server's connection, so without the SEEN memo a reload storm
    /// cloned, compared, and rewrote the whole cache hundreds of times
    /// (~30ms CPU each). Returns true when the file was written.
    pub fn sync_server(server: &str, config: &McpServerConfig, tools: &[McpToolDef]) -> bool {
        Self::sync_server_with(server, config, tools, catalog_digest(config, tools))
    }

    /// Body of [`Self::sync_server`] with a precomputed catalog digest, so
    /// async callers never serialize the catalog twice.
    fn sync_server_with(
        server: &str,
        config: &McpServerConfig,
        tools: &[McpToolDef],
        catalog: u64,
    ) -> bool {
        if memo_covers(server, config, catalog) {
            return false;
        }
        let _lock = match writer_lock() {
            Ok(lock) => lock,
            Err(err) => {
                crate::logging::warn(&format!(
                    "MCP: cannot acquire schema cache writer lock: {err}"
                ));
                return false;
            }
        };
        let mut cache = Self::load();
        let written = cache.update(server, config, tools.to_vec());
        if written {
            cache.save();
        }
        if let Ok(mut seen) = SEEN.lock() {
            seen.insert(server.to_string(), with_file_stamp(catalog));
        }
        written
    }

    /// Runtime twin of [`Self::sync_server`]: the writer-lock wait runs on
    /// the blocking pool, so a wedged peer cannot pin a tokio worker thread.
    pub async fn sync_server_async(
        server: &str,
        config: &McpServerConfig,
        tools: &[McpToolDef],
    ) -> bool {
        // The memo hit is the common case; check it borrowed before any clone.
        let catalog = catalog_digest(config, tools);
        if memo_covers(server, config, catalog) {
            return false;
        }
        let server = server.to_string();
        let config = config.clone();
        let tools = tools.to_vec();
        tokio::task::spawn_blocking(move || {
            Self::sync_server_with(&server, &config, &tools, catalog)
        })
        .await
        .is_ok_and(|written| written)
    }

    /// Insert/replace the cached schemas for a server. Returns true if the entry
    /// actually changed (new server, or different fingerprint/tools), so callers
    /// can avoid rewriting the file when nothing changed.
    pub fn update(
        &mut self,
        server: &str,
        config: &McpServerConfig,
        tools: Vec<McpToolDef>,
    ) -> bool {
        let fingerprint = fingerprint_config(config);
        let changed = match self.servers.get(server) {
            Some(existing) => {
                existing.fingerprint != fingerprint
                    || !tool_defs_equal(&existing.tools, &tools)
                    || (config.shared && config.is_stdio() && !self.recently_verified(server))
            }
            None => true,
        };
        if changed {
            Arc::make_mut(&mut self.servers).insert(
                server.to_string(),
                Arc::new(CachedServerSchemas {
                    fingerprint,
                    tools,
                    verified_at: (config.shared && config.is_stdio()).then(SystemTime::now),
                }),
            );
        }
        changed
    }

    /// Remove cached entries for servers no longer present in `current_servers`.
    /// Returns true if anything was pruned.
    pub fn retain_servers(&mut self, current_servers: &[String]) -> bool {
        let before = self.servers.len();
        if self
            .servers
            .keys()
            .all(|name| current_servers.iter().any(|n| n == name))
        {
            return false;
        }
        Arc::make_mut(&mut self.servers)
            .retain(|name, _| current_servers.iter().any(|n| n == name));
        self.servers.len() != before
    }

    /// Persist the cache to disk (best effort). Errors are logged, not returned,
    /// because a failed cache write must never break MCP functionality.
    pub fn save(&self) {
        let Some(path) = cache_path() else {
            return;
        };
        if let Err(err) = crate::storage::write_json_fast(&path, self) {
            crate::logging::error(&format!(
                "MCP schema cache: failed to write {}: {err}",
                path.display()
            ));
        }
    }

    /// Number of servers currently cached (for tests/diagnostics).
    pub fn server_count(&self) -> usize {
        self.servers.len()
    }
}

/// Structural equality of two tool-def lists (order-sensitive on name, but we
/// compare the full set so reordering by the server doesn't churn the cache).
fn tool_defs_equal(a: &[McpToolDef], b: &[McpToolDef]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let key = |t: &McpToolDef| {
        (
            t.name.clone(),
            t.description.clone(),
            t.input_schema.to_string(),
        )
    };
    let mut a_keys: Vec<_> = a.iter().map(key).collect();
    let mut b_keys: Vec<_> = b.iter().map(key).collect();
    a_keys.sort();
    b_keys.sort();
    a_keys == b_keys
}

#[cfg(test)]
#[path = "schema_cache_tests.rs"]
mod schema_cache_tests;

#[cfg(test)]
mod shared_snapshot_tests {
    use super::*;
    use serde_json::json;

    fn catalog() -> (McpSchemaCache, McpServerConfig) {
        let config: McpServerConfig = serde_json::from_value(json!({
            "command": "schema-server", "args": [], "env": {}, "shared": true
        }))
        .unwrap();
        let mut cache = McpSchemaCache::default();
        for server in ["alpha", "beta"] {
            let tools = (0..32)
                .map(|i| McpToolDef {
                    name: format!("tool_{i}"),
                    description: None,
                    input_schema: json!({
                        "type": "object",
                        "properties": {"payload": {
                            "type": "string", "description": "x".repeat(16_384),
                            "default": null
                        }}
                    }),
                })
                .collect();
            cache.update(server, &config, tools);
        }
        (cache, config)
    }

    #[test]
    fn large_schema_snapshots_share_and_mutate_in_isolation() {
        let (original, config) = catalog();
        let mut snapshot = original.clone();
        assert!(Arc::ptr_eq(&original.servers, &snapshot.servers));
        assert!(std::ptr::eq(
            original.tools_for("alpha", &config).unwrap(),
            snapshot.tools_for("alpha", &config).unwrap()
        ));
        assert!(!snapshot.update(
            "alpha",
            &config,
            original.tools_for("alpha", &config).unwrap().to_vec()
        ));
        assert!(!snapshot.retain_servers(&["alpha".into(), "beta".into()]));
        assert!(Arc::ptr_eq(&original.servers, &snapshot.servers));

        assert!(snapshot.update("alpha", &config, vec![]));
        assert!(!Arc::ptr_eq(&original.servers, &snapshot.servers));
        assert!(Arc::ptr_eq(
            &original.servers["beta"],
            &snapshot.servers["beta"]
        ));
        assert_eq!(original.tools_for("alpha", &config).unwrap().len(), 32);
        assert!(snapshot.tools_for("alpha", &config).unwrap().is_empty());
        let before_prune = snapshot.clone();
        assert!(snapshot.retain_servers(&["beta".into()]));
        assert_eq!(before_prune.server_count(), 2);
        assert_eq!(original.server_count(), 2);
        assert_eq!(snapshot.server_count(), 1);
        assert!(Arc::ptr_eq(
            &before_prune.servers["beta"],
            &snapshot.servers["beta"]
        ));
    }

    #[test]
    fn large_schema_json_is_byte_identical_to_legacy() {
        #[derive(Serialize, Deserialize)]
        struct LegacyCache {
            version: u32,
            servers: BTreeMap<String, CachedServerSchemas>,
        }
        let (cache, _) = catalog();
        let legacy = LegacyCache {
            version: CACHE_VERSION,
            servers: cache
                .servers
                .iter()
                .map(|(k, v)| (k.clone(), v.as_ref().clone()))
                .collect(),
        };
        let bytes = serde_json::to_vec_pretty(&legacy).unwrap();
        assert!(bytes.len() > 1_000_000);
        assert_eq!(bytes, serde_json::to_vec_pretty(&cache).unwrap());
        let decoded: McpSchemaCache = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(bytes, serde_json::to_vec_pretty(&decoded).unwrap());
        assert!(
            String::from_utf8(bytes)
                .unwrap()
                .contains("\"description\": null")
        );
    }

    #[test]
    fn large_schema_load_memo_shares_and_respects_path_and_file_changes() {
        let _guard = crate::storage::lock_test_env();
        struct RestoreHome(Option<std::ffi::OsString>);
        impl Drop for RestoreHome {
            fn drop(&mut self) {
                match &self.0 {
                    Some(home) => jcode_env::set_var("JCODE_HOME", home),
                    None => jcode_env::remove_var("JCODE_HOME"),
                }
            }
        }
        let _restore = RestoreHome(jcode_env::var_os("JCODE_HOME"));
        let first_home = tempfile::tempdir().unwrap();
        let second_home = tempfile::tempdir().unwrap();
        jcode_env::set_var("JCODE_HOME", first_home.path());
        let (cache, config) = catalog();
        cache.save();
        let first = McpSchemaCache::load();
        let mut second = McpSchemaCache::load();
        assert!(Arc::ptr_eq(&first.servers, &second.servers));
        assert!(Arc::ptr_eq(
            &first.servers["alpha"],
            &second.servers["alpha"]
        ));
        second.update("alpha", &config, vec![]);
        let unchanged = McpSchemaCache::load();
        assert!(Arc::ptr_eq(&first.servers, &unchanged.servers));
        second.save();
        let changed = McpSchemaCache::load();
        assert!(!Arc::ptr_eq(&first.servers, &changed.servers));
        assert!(changed.tools_for("alpha", &config).unwrap().is_empty());
        assert_eq!(first.tools_for("alpha", &config).unwrap().len(), 32);
        jcode_env::set_var("JCODE_HOME", second_home.path());
        cache.save();
        let other_path = McpSchemaCache::load();
        assert!(!Arc::ptr_eq(&first.servers, &other_path.servers));
        assert_eq!(other_path.tools_for("alpha", &config).unwrap().len(), 32);
        std::fs::write(cache_path().unwrap(), "{\"version\":999,\"servers\":{}}").unwrap();
        assert_eq!(McpSchemaCache::load().server_count(), 0);
    }
}
