//! Tests for the MCP tool-schema disk cache.

use super::*;
use crate::mcp::protocol::McpServerConfig;
use serde_json::json;
use std::collections::HashMap;

fn cfg(command: &str, args: &[&str]) -> McpServerConfig {
    McpServerConfig {
        command: command.to_string(),
        args: args.iter().map(|s| s.to_string()).collect(),
        env: HashMap::new(),
        shared: true,
        transport: None,
        url: None,
        headers: HashMap::new(),
        enabled: None,
        disabled: None,
        timeout_secs: None,
    }
}

fn tool(name: &str) -> McpToolDef {
    McpToolDef {
        name: name.to_string(),
        description: Some(format!("{name} desc")),
        input_schema: json!({"type": "object"}),
    }
}

#[test]
fn fingerprint_is_stable_and_sensitive() {
    let a = cfg("node", &["server.js"]);
    let b = cfg("node", &["server.js"]);
    assert_eq!(
        fingerprint_config(&a),
        fingerprint_config(&b),
        "identical configs must fingerprint equally"
    );

    // Different args -> different fingerprint.
    let c = cfg("node", &["other.js"]);
    assert_ne!(fingerprint_config(&a), fingerprint_config(&c));

    // Different command -> different fingerprint.
    let d = cfg("python", &["server.js"]);
    assert_ne!(fingerprint_config(&a), fingerprint_config(&d));

    // Different shared flag -> different fingerprint.
    let mut e = cfg("node", &["server.js"]);
    e.shared = false;
    assert_ne!(fingerprint_config(&a), fingerprint_config(&e));
}

#[test]
fn fingerprint_env_order_independent() {
    let mut a = cfg("node", &["s.js"]);
    a.env.insert("A".into(), "1".into());
    a.env.insert("B".into(), "2".into());
    let mut b = cfg("node", &["s.js"]);
    b.env.insert("B".into(), "2".into());
    b.env.insert("A".into(), "1".into());
    assert_eq!(
        fingerprint_config(&a),
        fingerprint_config(&b),
        "env map ordering must not affect fingerprint"
    );

    let mut c = cfg("node", &["s.js"]);
    c.env.insert("A".into(), "different".into());
    assert_ne!(fingerprint_config(&a), fingerprint_config(&c));
}

#[test]
fn fingerprint_is_sensitive_to_http_url_and_headers() {
    let mut a = cfg("", &[]);
    a.transport = Some("http".to_string());
    a.url = Some("https://one.example/mcp".to_string());
    a.headers
        .insert("Authorization".to_string(), "Bearer one".to_string());

    let mut changed_url = a.clone();
    changed_url.url = Some("https://two.example/mcp".to_string());
    assert_ne!(fingerprint_config(&a), fingerprint_config(&changed_url));

    let mut changed_header = a.clone();
    changed_header
        .headers
        .insert("Authorization".to_string(), "Bearer two".to_string());
    assert_ne!(fingerprint_config(&a), fingerprint_config(&changed_header));
}

#[test]
fn tools_for_respects_fingerprint() {
    let mut cache = McpSchemaCache::default();
    let config = cfg("node", &["s.js"]);
    cache.update("srv", &config, vec![tool("alpha"), tool("beta")]);

    // Same config -> cached tools returned.
    let got = cache.tools_for("srv", &config).expect("cached tools");
    assert_eq!(got.len(), 2);

    // Reconfigured server -> stale schemas must NOT be returned.
    let reconfigured = cfg("node", &["s2.js"]);
    assert!(
        cache.tools_for("srv", &reconfigured).is_none(),
        "config change must invalidate cached schemas"
    );

    // Unknown server -> None.
    assert!(cache.tools_for("nope", &config).is_none());
}

#[test]
fn only_recent_matching_shared_stdio_catalogs_defer_process_startup() {
    let mut cache = McpSchemaCache::default();
    let mut config = cfg("server", &["one"]);
    assert!(!cache.can_defer("s", &config));
    cache.update("s", &config, vec![]);
    assert!(
        cache.can_defer("s", &config),
        "an empty catalog is a real result"
    );
    assert!(!cache.can_defer("s", &cfg("server", &["two"])));
    let entry = Arc::make_mut(Arc::make_mut(&mut cache.servers).get_mut("s").unwrap());
    entry.verified_at = Some(SystemTime::now() - REFRESH_AFTER - Duration::from_secs(1));
    assert!(!cache.can_defer("s", &config));
    assert!(
        cache.tools_for("s", &config).is_some(),
        "keep advertising while refreshing"
    );
    assert!(cache.update("s", &config, vec![]));
    assert!(cache.can_defer("s", &config));
    config.shared = false;
    cache.update("s", &config, vec![tool("stateful")]);
    assert!(!cache.can_defer("s", &config));
    let remote = serde_json::from_value(json!({"url":"https://example.invalid/"})).unwrap();
    cache.update("s", &remote, vec![tool("remote")]);
    assert!(!cache.can_defer("s", &remote));
}

#[test]
fn update_reports_change_only_on_diff() {
    let mut cache = McpSchemaCache::default();
    let config = cfg("node", &["s.js"]);

    assert!(
        cache.update("srv", &config, vec![tool("a")]),
        "new entry changes"
    );
    assert!(
        !cache.update("srv", &config, vec![tool("a")]),
        "identical re-update must not be marked changed"
    );
    assert!(
        cache.update("srv", &config, vec![tool("a"), tool("b")]),
        "added tool must be marked changed"
    );
    // Tool reordering should NOT count as a change (set comparison).
    assert!(
        !cache.update("srv", &config, vec![tool("b"), tool("a")]),
        "reordered identical tools must not churn the cache"
    );
}

#[test]
fn retain_prunes_removed_servers() {
    let mut cache = McpSchemaCache::default();
    let config = cfg("node", &["s.js"]);
    cache.update("keep", &config, vec![tool("a")]);
    cache.update("drop", &config, vec![tool("b")]);
    assert_eq!(cache.server_count(), 2);

    let pruned = cache.retain_servers(&["keep".to_string()]);
    assert!(pruned, "retain must report pruning");
    assert_eq!(cache.server_count(), 1);
    assert!(cache.tools_for("keep", &config).is_some());
    assert!(cache.tools_for("drop", &config).is_none());

    // No-op retain reports false.
    assert!(!cache.retain_servers(&["keep".to_string()]));
}

#[test]
fn load_save_roundtrip_via_temp_home() {
    let _guard = crate::storage::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    // Point the jcode dir at a temp location.
    jcode_env::set_var("JCODE_HOME", tmp.path());

    let mut cache = McpSchemaCache::default();
    let config = cfg("node", &["s.js"]);
    cache.update("srv", &config, vec![tool("alpha")]);
    cache.save();

    let reloaded = McpSchemaCache::load();
    let tools = reloaded.tools_for("srv", &config).expect("reloaded tools");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "alpha");

    jcode_env::remove_var("JCODE_HOME");
}

/// Every session reports each shared server's connection. Only the first
/// report of a catalog should touch the file; identical repeats must be free,
/// and an external rewrite of the file must not be masked by the memo.
#[test]
fn sync_server_writes_once_skips_repeats_and_notices_external_edits() {
    let _guard = crate::storage::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    jcode_env::set_var("JCODE_HOME", tmp.path());
    let config = cfg("node", &["sync.js"]);
    let tools = vec![tool("alpha"), tool("beta")];

    assert!(McpSchemaCache::sync_server("sync-srv", &config, &tools));
    assert!(
        !McpSchemaCache::sync_server("sync-srv", &config, &tools),
        "identical repeat must not rewrite"
    );

    // Another process wipes the cache: the next report must restore it.
    std::thread::sleep(std::time::Duration::from_millis(20));
    McpSchemaCache::default().save();
    assert!(
        McpSchemaCache::load()
            .tools_for("sync-srv", &config)
            .is_none()
    );
    McpSchemaCache::sync_server("sync-srv", &config, &tools);
    let restored = McpSchemaCache::load();
    assert_eq!(
        restored.tools_for("sync-srv", &config).map(|t| t.len()),
        Some(2),
        "external edit must not be masked by the in-process memo"
    );

    // A changed catalog is written.
    let fewer = vec![tool("alpha")];
    assert!(McpSchemaCache::sync_server("sync-srv", &config, &fewer));
    assert_eq!(
        McpSchemaCache::load()
            .tools_for("sync-srv", &config)
            .map(|t| t.len()),
        Some(1)
    );
    jcode_env::remove_var("JCODE_HOME");
}

/// A wedged peer holding the schema-cache lock must not hang the writer:
/// `sync_server` gives up on the deadline and reports that nothing was
/// written, instead of blocking its thread forever. `lock_test_env` serializes
/// every test that touches JCODE_HOME, so the peer lock cannot leak.
#[test]
fn sync_server_gives_up_when_peer_holds_writer_lock() {
    let _guard = crate::storage::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    jcode_env::set_var("JCODE_HOME", tmp.path());
    let lock_path = cache_path().unwrap().with_extension("lock");
    std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
    let peer = std::fs::File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    peer.lock().expect("test peer must hold the writer lock");

    let config = cfg("node", &["wedged.js"]);
    let started = std::time::Instant::now();
    assert!(!McpSchemaCache::sync_server("srv", &config, &[tool("a")]));
    assert!(started.elapsed() >= WRITER_LOCK_TIMEOUT);
    assert!(started.elapsed() < WRITER_LOCK_TIMEOUT * 10);
    assert!(
        McpSchemaCache::load().tools_for("srv", &config).is_none(),
        "a wedged peer must not produce a cached catalog"
    );

    drop(peer);
    assert!(
        McpSchemaCache::sync_server("srv", &config, &[tool("a")]),
        "once the peer releases, the same report must write"
    );
    jcode_env::remove_var("JCODE_HOME");
}

/// `sync_server_async` must park the writer-lock wait on the blocking pool.
/// Here the runtime has a single worker: a peer holds the flock, one task
/// awaits the lock, and an unrelated task must still make progress. If the
/// wait blocked the worker thread, the probe could not beat the lock's own
/// `WRITER_LOCK_TIMEOUT` window. `lock_test_env` serializes tests touching
/// JCODE_HOME, so the peer lock cannot leak.
#[tokio::test]
async fn sync_server_async_does_not_pin_the_single_runtime_worker() {
    let _guard = crate::storage::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    jcode_env::set_var("JCODE_HOME", tmp.path());
    let lock_path = cache_path().unwrap().with_extension("lock");
    std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
    let peer = std::fs::File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    peer.lock().expect("test peer must hold the writer lock");

    let config = cfg("node", &["wedged-async.js"]);
    let (waiter, deadline) = {
        let config = config.clone();
        let tools = vec![tool("a")];
        // Arm the clock before the waiter exists: if the lock wait blocked the
        // runtime thread, the probe below must miss its deadline, not start
        // after the blocking already finished.
        let deadline =
            std::time::Instant::now() + WRITER_LOCK_TIMEOUT - std::time::Duration::from_millis(50);
        let waiter =
            tokio::spawn(
                async move { McpSchemaCache::sync_server_async("srv", &config, &tools).await },
            );
        (waiter, deadline)
    };
    let probe = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), async {
        for _ in 0..10 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(
        probe.is_ok(),
        "unrelated task must progress while a peer holds the writer lock"
    );
    assert!(!waiter.await.unwrap());
    assert!(
        McpSchemaCache::load().tools_for("srv", &config).is_none(),
        "a wedged peer must not produce a cached catalog"
    );

    drop(peer);
    assert!(
        McpSchemaCache::sync_server_async("srv", &config, &[tool("a")]).await,
        "once the peer releases, the same report must write"
    );
    jcode_env::remove_var("JCODE_HOME");
}
