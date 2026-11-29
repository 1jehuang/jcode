//! Runtime-owned model usage. Historical picker selections are read separately.
//!
//! Agent turns with persisted responses are recorded prospectively in SQLite. A turn can have
//! many tool continuations but contributes at most once to each serving route.
//! A dedicated delta event refreshes client caches without taking an Agent lock
//! or rebuilding the full provider catalog after every response.
use anyhow::Result;
use jcode_provider_core::{ModelRoute, ModelRouteApiMethod, Provider, ResolvedCredential};
use jcode_usage_types::ModelUsage;
use rusqlite::{Connection, params};
use serde::Deserialize;
use std::{collections::HashMap, path::Path, time::Duration};

type RouteKey = (String, String, String);

static USAGE_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Cheap invalidation token for enriched catalogs, including other processes'
/// SQLite WAL writes and legacy picker selections. This never opens SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CatalogUsageRevision {
    generation: u64,
    files: Vec<(std::path::PathBuf, Option<UsageFileStamp>)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct UsageFileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    changed: (i64, i64),
}

fn usage_file_stamp(path: &Path) -> Option<UsageFileStamp> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            crate::logging::debug(&format!(
                "Cannot inspect usage file {}: {error}",
                path.display()
            ));
            return None;
        }
    };
    let modified = match metadata.modified() {
        Ok(modified) => Some(modified),
        Err(error) => {
            crate::logging::debug(&format!(
                "Usage file timestamp unavailable for {}: {error}",
                path.display()
            ));
            None
        }
    };
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Some(UsageFileStamp {
        len: metadata.len(),
        modified,
        #[cfg(unix)]
        inode: metadata.ino(),
        #[cfg(unix)]
        changed: (metadata.ctime(), metadata.ctime_nsec()),
    })
}

pub fn catalog_usage_revision() -> CatalogUsageRevision {
    let mut paths = Vec::new();
    if let Ok(db) = path() {
        let mut wal = db.as_os_str().to_os_string();
        wal.push("-wal");
        paths.extend([db, wal.into()]);
    }
    if let Ok(dir) = crate::storage::app_config_dir() {
        paths.push(dir.join("model_picker_usage.json"));
    }
    usage_revision_for_paths(paths)
}

fn usage_revision_for_paths(paths: Vec<std::path::PathBuf>) -> CatalogUsageRevision {
    CatalogUsageRevision {
        generation: USAGE_GENERATION.load(std::sync::atomic::Ordering::Acquire),
        files: paths
            .into_iter()
            .map(|path| {
                let stamp = usage_file_stamp(&path);
                (path, stamp)
            })
            .collect(),
    }
}

fn key(model: &str, provider: &str, api_method: &str) -> RouteKey {
    let provider = jcode_provider_core::normalize_model_route_provider_label(provider);
    let provider = match provider.as_str() {
        "claude" => "anthropic",
        "google" => "gemini",
        "awsbedrock" => "bedrock",
        "githubcopilot" | "copilotcode" => "copilot",
        other => other,
    };
    (
        model.trim().to_string(),
        provider.to_string(),
        jcode_provider_core::RuntimeKey::from_api_method(
            &ModelRouteApiMethod::parse(api_method),
            provider,
        )
        .stable_id(),
    )
}

fn open(path: &Path, now: u64) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.execute_batch("PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS tracking (id INTEGER PRIMARY KEY CHECK(id=1), started INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS turns (
          turn_id TEXT NOT NULL, model TEXT NOT NULL, provider TEXT NOT NULL,
          api_method TEXT NOT NULL, last_used INTEGER NOT NULL,
          PRIMARY KEY(turn_id, model, provider, api_method));
        CREATE INDEX IF NOT EXISTS turns_route ON turns(model, provider, api_method);")?;
    db.execute(
        "INSERT OR IGNORE INTO tracking(id, started) VALUES(1, ?1)",
        [now],
    )?;
    Ok(db)
}

fn path() -> Result<std::path::PathBuf> {
    Ok(crate::storage::jcode_dir()?.join("model-usage-v1.sqlite3"))
}

fn now() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
}

fn record_at(
    db: &Connection,
    turn_id: &str,
    route: &ModelRoute,
    timestamp: u64,
) -> Result<ModelUsage> {
    let (model, provider, method) = key(&route.model, &route.provider, &route.api_method);
    db.execute(
        "INSERT INTO turns(turn_id, model, provider, api_method, last_used)
        VALUES(?1, ?2, ?3, ?4, ?5)
        ON CONFLICT(turn_id, model, provider, api_method)
        DO UPDATE SET last_used = MAX(last_used, excluded.last_used)",
        params![turn_id, model, provider, method, timestamp],
    )?;
    let started = db.query_row("SELECT started FROM tracking WHERE id=1", [], |row| {
        row.get(0)
    })?;
    Ok(db.query_row("SELECT COUNT(*), MAX(last_used) FROM turns WHERE model=?1 AND provider=?2 AND api_method=?3",
        params![model, provider, method], |row| Ok(ModelUsage {
            count: row.get(0)?, last_used_unix_secs: row.get(1)?,
            tracking_started_unix_secs: Some(started), ..Default::default()
        }))?)
}

#[derive(Default, Deserialize)]
struct LegacyStore {
    version: u8,
    selections: HashMap<String, LegacyEntry>,
}
#[derive(Deserialize)]
struct LegacyEntry {
    count: u64,
    last_selected_unix_secs: u64,
}

fn legacy_selections(path: &Path) -> HashMap<RouteKey, ModelUsage> {
    let Ok(store) = crate::storage::read_json::<LegacyStore>(path) else {
        return HashMap::new();
    };
    if store.version != 1 {
        return HashMap::new();
    }
    let mut result: HashMap<RouteKey, ModelUsage> = HashMap::new();
    for (identity, entry) in store.selections {
        let parts: Vec<_> = identity.split('\u{1f}').collect();
        if parts.len() != 4 || entry.count == 0 {
            continue;
        }
        let usage = result.entry(key(parts[0], parts[1], parts[2])).or_default();
        usage.selection_count = usage.selection_count.saturating_add(entry.count);
        usage.last_selected_unix_secs = usage
            .last_selected_unix_secs
            .max(Some(entry.last_selected_unix_secs));
    }
    result
}

fn legacy() -> HashMap<RouteKey, ModelUsage> {
    crate::storage::app_config_dir()
        .ok()
        .map(|dir| legacy_selections(&dir.join("model_picker_usage.json")))
        .unwrap_or_default()
}

/// Recorded response-bearing turns grouped by stable authentication/runtime method.
/// A turn using several models through one method is counted once. This read-only
/// view never initializes tracking, reads transcripts, or exposes credential data.
/// Errors (including absent tracking) mean usage is unknown, not measured zero.
pub fn method_usage_counts() -> Result<HashMap<String, u64>> {
    method_usage_counts_at(&path()?)
}

fn method_usage_counts_at(path: &Path) -> Result<HashMap<String, u64>> {
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(2))?;
    let mut query =
        db.prepare("SELECT api_method, COUNT(DISTINCT turn_id) FROM turns GROUP BY api_method")?;
    Ok(query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<HashMap<String, u64>>>()?)
}

/// Add local usage to provider-owned catalog rows. Failure leaves usage unknown,
/// never fabricated zero. No transcript loading or historical inference occurs.
type RouteUsageRow = (RouteKey, u64, Option<u64>);

type UsageAggregate = (u64, HashMap<RouteKey, ModelUsage>);

#[derive(Default)]
struct UsageAggregateMemo {
    entry: Option<(CatalogUsageRevision, std::sync::Arc<UsageAggregate>)>,
}

impl UsageAggregateMemo {
    fn get(
        &mut self,
        revision: CatalogUsageRevision,
        read: impl FnOnce() -> Result<UsageAggregate>,
        current_revision: impl FnOnce() -> CatalogUsageRevision,
    ) -> Result<std::sync::Arc<UsageAggregate>> {
        if let Some((cached_revision, aggregate)) = &self.entry
            && *cached_revision == revision
        {
            return Ok(std::sync::Arc::clone(aggregate));
        }
        // Do not memoize transient SQLite errors as an authoritative unknown
        // aggregate. A later build must retry even if no file stamp changed.
        let aggregate = std::sync::Arc::new(read()?);
        if current_revision() == revision {
            self.entry = Some((revision, std::sync::Arc::clone(&aggregate)));
        }
        Ok(aggregate)
    }
}

static USAGE_AGGREGATE_MEMO: std::sync::Mutex<UsageAggregateMemo> =
    std::sync::Mutex::new(UsageAggregateMemo { entry: None });

fn usage_aggregate() -> Result<std::sync::Arc<UsageAggregate>> {
    // Single-flight the aggregate read and publication. Read the revision only
    // after acquiring the mutex so an older waiter cannot replace a newer memo.
    USAGE_AGGREGATE_MEMO
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(
            catalog_usage_revision(),
            read_usage_aggregate,
            catalog_usage_revision,
        )
}

fn read_usage_aggregate() -> Result<UsageAggregate> {
    let db = Connection::open_with_flags(path()?, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(2))?;
    let started = db.query_row("SELECT started FROM tracking WHERE id=1", [], |row| {
        row.get(0)
    })?;
    let mut query = db.prepare("SELECT model, provider, api_method, COUNT(*), MAX(last_used) FROM turns GROUP BY model, provider, api_method")?;
    let rows: Vec<RouteUsageRow> = query
        .query_map([], |row| {
            Ok((
                (row.get(0)?, row.get(1)?, row.get(2)?),
                row.get(3)?,
                row.get(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let usage = rows
        .into_iter()
        .map(|(key, count, last_used)| {
            (
                key,
                ModelUsage {
                    count,
                    last_used_unix_secs: last_used,
                    ..Default::default()
                },
            )
        })
        .collect();
    Ok((started, usage))
}

pub fn enrich_routes(routes: &mut [ModelRoute]) {
    // Legacy selections remain independently retried on every read. A failed
    // legacy file read must not become sticky behind the SQLite memo either.
    let mut usage = legacy();
    let aggregate = match usage_aggregate() {
        Ok(aggregate) => Some(aggregate),
        Err(error) => {
            crate::logging::warn(&format!("Could not load model usage aggregate: {error:#}"));
            None
        }
    };
    let started = aggregate.as_ref().map(|aggregate| aggregate.0);
    if let Some(aggregate) = aggregate.as_ref() {
        for (key, recorded) in &aggregate.1 {
            let entry = usage.entry(key.clone()).or_default();
            entry.count = recorded.count;
            entry.last_used_unix_secs = recorded.last_used_unix_secs;
        }
    }
    for route in routes {
        let mut entry = usage
            .get(&key(&route.model, &route.provider, &route.api_method))
            .cloned()
            .unwrap_or_default();
        entry.tracking_started_unix_secs = started;
        route.usage = (started.is_some() || entry.selection_count > 0).then_some(entry);
    }
}

/// Resolve a catalog row using live serving identity, including credential mode
/// and explicit OpenRouter pins. Ambiguous identities remain unrecorded rather
/// than crediting an unrelated route.
pub fn serving_route(provider: &dyn Provider, selected_method: Option<&str>) -> Option<ModelRoute> {
    use jcode_provider_core::oauth_account_label;

    let model = provider.model();
    let display = provider.display_name();
    let provider_name = jcode_provider_core::normalize_model_route_provider_label(provider.name());
    let expected_method = match (
        provider_name.as_str(),
        provider.active_resolved_credential(),
    ) {
        ("claude" | "anthropic", Some(ResolvedCredential::ApiKey)) => Some("anthropic-api-key"),
        ("claude" | "anthropic", Some(ResolvedCredential::Oauth)) => Some("claude-oauth"),
        ("openai", Some(ResolvedCredential::ApiKey)) => Some("openai-api-key"),
        ("openai", Some(ResolvedCredential::Oauth)) => Some("openai-oauth"),
        ("copilot", _) => Some("copilot"),
        ("cursor", _) => Some("cursor"),
        ("bedrock", _) => Some("bedrock"),
        ("gemini", _) => Some("code-assist-oauth"),
        ("antigravity", _) => Some("https"),
        _ => None,
    };
    let expected_method = expected_method.map(ModelRouteApiMethod::parse);
    let catalog_model = crate::provider::openrouter_catalog_model_id(&model);
    let pin = provider.explicit_provider_pin_for_current_model();
    let mut candidates: Vec<_> = provider
        .model_routes()
        .into_iter()
        .filter(|route| {
            // Reject unrelated models before parsing methods or provider labels.
            let exact_model = route.model == model;
            if !exact_model && catalog_model.as_deref() != Some(route.model.as_str()) {
                return false;
            }
            let method = route.api_method_kind();
            if !exact_model && !method.is_openrouter() {
                return false;
            }
            let same_provider = if let Some(pin) = pin.as_ref() {
                method.is_openrouter() && route.provider.eq_ignore_ascii_case(pin)
            } else {
                jcode_provider_core::model_route_provider_labels_match(&route.provider, &display)
            };
            same_provider
                && expected_method
                    .as_ref()
                    .is_none_or(|expected| method == *expected)
        })
        .collect();
    if candidates.len() > 1
        && let Some(method) = selected_method
    {
        let method = ModelRouteApiMethod::parse(method);
        candidates.retain(|route| route.api_method_kind() == method);
    }
    let selected_account = selected_method.and_then(oauth_account_label);
    let has_oauth_route = candidates.iter().any(|route| {
        matches!(
            route.api_method_kind(),
            ModelRouteApiMethod::OpenAIOAuth | ModelRouteApiMethod::ClaudeOAuth
        )
    });
    if has_oauth_route {
        let serving_account = provider.serving_oauth_account_label();
        let selected_kind = selected_method.map(ModelRouteApiMethod::parse);
        candidates.retain(|route| {
            let kind = route.api_method_kind();
            if !matches!(kind, ModelRouteApiMethod::OpenAIOAuth | ModelRouteApiMethod::ClaudeOAuth) {
                return true;
            }
            let account = serving_account.as_deref().or_else(|| {
                selected_account.filter(|_| selected_kind.as_ref() == Some(&kind))
            });
            account.is_none_or(|label| oauth_account_label(&route.api_method) == Some(label))
        });
    }
    (candidates.len() == 1).then(|| candidates.remove(0))
}

/// Record one persisted response within an agent turn. Repeated continuations
/// update recency but do not increment count. All interfaces use this same hook.
pub fn record_turn(turn_id: &str, route: &ModelRoute) -> Result<ModelUsage> {
    let timestamp = now();
    let mut usage = record_at(&open(&path()?, timestamp)?, turn_id, route, timestamp)?;
    USAGE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
    if let Some(selection) = legacy().get(&key(&route.model, &route.provider, &route.api_method)) {
        usage.selection_count = selection.selection_count;
        usage.last_selected_unix_secs = selection.last_selected_unix_secs;
    }
    Ok(usage)
}

#[cfg(test)]
mod serving_route_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_aggregate_memo_reuses_until_revision_changes_and_retries_errors() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("usage.sqlite3");
        let db = open(&db_path, 1).unwrap();
        let revision = || {
            usage_revision_for_paths(vec![db_path.clone(), dir.path().join("usage.sqlite3-wal")])
        };
        let mut memo = UsageAggregateMemo::default();
        let first_revision = revision();
        let first = memo
            .get(first_revision.clone(), || Ok((1, HashMap::new())), revision)
            .unwrap();
        let again = memo
            .get(
                first_revision.clone(),
                || panic!("unchanged revision must hit"),
                revision,
            )
            .unwrap();
        assert!(std::sync::Arc::ptr_eq(&first, &again));

        record_at(&db, "external-write", &route("openai-oauth"), 2).unwrap();
        let changed = revision();
        assert_ne!(first_revision, changed);
        assert!(
            memo.get(
                changed.clone(),
                || anyhow::bail!("temporarily locked"),
                revision
            )
            .is_err()
        );
        let recovered = memo
            .get(changed.clone(), || Ok((2, HashMap::new())), revision)
            .unwrap();
        assert!(!std::sync::Arc::ptr_eq(&first, &recovered));
        assert_eq!(recovered.0, 2);

        // A write during the aggregate read must not publish that old result
        // under the pre-write revision, even if it was a successful SQL read.
        let mut racing = UsageAggregateMemo::default();
        racing
            .get(
                changed,
                || {
                    record_at(&db, "racing-write", &route("openai-oauth"), 3)?;
                    Ok((2, HashMap::new()))
                },
                revision,
            )
            .unwrap();
        assert!(racing.entry.is_none());
        assert_eq!(
            racing
                .get(revision(), || Ok((3, HashMap::new())), revision)
                .unwrap()
                .0,
            3
        );
    }

    #[test]
    fn usage_aggregate_enrichment_tracks_external_writes_and_unknown_failures() {
        let _guard = crate::storage::lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        let prev_home = std::env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", dir.path());
        assert!(
            usage_aggregate().is_err(),
            "missing database is not a measured zero"
        );
        let db = open(&path().unwrap(), 1).unwrap();
        record_at(&db, "turn-1", &route("openai-oauth"), 2).unwrap();
        let first = usage_aggregate().unwrap();
        assert!(std::sync::Arc::ptr_eq(&first, &usage_aggregate().unwrap()));
        let mut routes = vec![route("openai-oauth")];
        enrich_routes(&mut routes);
        assert_eq!(routes[0].usage.as_ref().unwrap().count, 1);
        // record_at deliberately does not bump our process generation: this
        // exercises the same WAL-stamp invalidation as another process writing.
        record_at(&db, "turn-2", &route("openai-oauth"), 3).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&first, &usage_aggregate().unwrap()));
        enrich_routes(&mut routes);
        assert_eq!(routes[0].usage.as_ref().unwrap().count, 2);
        drop(db);
        match prev_home {
            Some(value) => crate::env::set_var("JCODE_HOME", value),
            None => crate::env::remove_var("JCODE_HOME"),
        }
    }

    #[test]
    fn catalog_usage_revision_detects_wal_legacy_and_scope_changes() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("usage.sqlite3");
        let wal_path = dir.path().join("usage.sqlite3-wal");
        let legacy_path = dir.path().join("model_picker_usage.json");
        let paths = vec![db_path.clone(), wal_path.clone(), legacy_path.clone()];
        let absent = usage_revision_for_paths(paths.clone());
        assert_eq!(absent, usage_revision_for_paths(paths.clone()));
        let db = open(&db_path, 1).unwrap();
        let initialized = usage_revision_for_paths(paths.clone());
        assert_ne!(absent, initialized);
        record_at(&db, "external-turn", &route("openai-oauth"), 2).unwrap();
        let written = usage_revision_for_paths(paths.clone());
        assert_ne!(initialized, written, "WAL write must invalidate enrichment");
        std::fs::write(&legacy_path, "{}").unwrap();
        let legacy = usage_revision_for_paths(paths.clone());
        assert_ne!(written, legacy);
        std::fs::remove_file(&legacy_path).unwrap();
        assert_ne!(legacy, usage_revision_for_paths(paths));
        assert_ne!(
            absent,
            usage_revision_for_paths(vec![dir.path().join("other.sqlite3")])
        );
    }

    fn route(method: &str) -> ModelRoute {
        ModelRoute {
            model: "test-model".into(),
            provider: "OpenAI".into(),
            api_method: method.into(),
            available: true,
            detail: String::new(),
            cheapness: None,
            usage: None,
        }
    }

    #[test]
    fn continuations_count_once_per_turn_and_route_and_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.sqlite3");
        let db = open(&path, 10).unwrap();
        let oauth = route("openai-oauth");
        assert_eq!(record_at(&db, "turn-1", &oauth, 20).unwrap().count, 1);
        let continued = record_at(&db, "turn-1", &oauth, 30).unwrap();
        assert_eq!(continued.count, 1);
        assert_eq!(continued.last_used_unix_secs, Some(30));
        assert_eq!(
            record_at(&db, "turn-1", &oauth, 25)
                .unwrap()
                .last_used_unix_secs,
            Some(30)
        );
        assert_eq!(record_at(&db, "turn-2", &oauth, 40).unwrap().count, 2);
        assert_eq!(
            record_at(&db, "turn-1", &route("openai-api"), 40)
                .unwrap()
                .count,
            1
        );
        drop(db);
        let db = open(&path, 50).unwrap();
        let resumed = record_at(&db, "turn-2", &oauth, 60).unwrap();
        assert_eq!(resumed.count, 2);
        assert_eq!(resumed.tracking_started_unix_secs, Some(10));
        assert_eq!(resumed.selection_count, 0);
    }

    #[test]
    fn concurrent_connections_do_not_lose_turns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.sqlite3");
        drop(open(&path, 1).unwrap());
        let workers: Vec<_> = (0..8)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let db = open(&path, 1).unwrap();
                    record_at(&db, &format!("turn-{i}"), &route("openai-oauth"), 2 + i).unwrap();
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        let result = record_at(
            &open(&path, 10).unwrap(),
            "turn-0",
            &route("openai-oauth"),
            10,
        )
        .unwrap();
        assert_eq!(result.count, 8);
    }

    #[test]
    fn legacy_selections_are_separate_and_efforts_aggregate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model_picker_usage.json");
        let contents = serde_json::json!({"version":1,"selections":{
            "test-model\u{1f}OpenAI\u{1f}openai-api\u{1f}high": {"count":3,"last_selected_unix_secs":40},
            "test-model\u{1f}OpenAI\u{1f}openai-api-key\u{1f}low": {"count":2,"last_selected_unix_secs":20},
            "bad-key": {"count":100,"last_selected_unix_secs":99}
        }});
        std::fs::write(&path, contents.to_string()).unwrap();
        let entries = legacy_selections(&path);
        assert_eq!(entries.len(), 1);
        let usage = &entries[&key("test-model", "OpenAI", "openai-api-key")];
        assert_eq!(usage.selection_count, 5);
        assert_eq!(usage.last_selected_unix_secs, Some(40));
        assert_eq!(usage.count, 0);
        assert_eq!(usage.last_used_unix_secs, None);
        assert_eq!(usage.tracking_started_unix_secs, None);
        std::fs::write(&path, "corrupt").unwrap();
        assert!(legacy_selections(&path).is_empty());
        std::fs::write(&path, r#"{"version":2,"selections":{}}"#).unwrap();
        assert!(legacy_selections(&path).is_empty());
    }

    #[test]
    fn aliases_normalize_without_collapsing_distinct_routes() {
        assert_eq!(
            key("m", "Claude", "claude-api"),
            key("m", "Anthropic", "anthropic-api-key")
        );
        assert_ne!(
            key("m", "OpenAI", "openai-api"),
            key("m", "OpenAI", "openai-oauth")
        );
        assert_ne!(
            key("m", "NIM", "openai-compatible:nim"),
            key("m", "NIM", "openai-compatible:other")
        );
    }
}

#[cfg(test)]
mod method_usage_tests {
    use super::*;

    #[test]
    fn method_counts_deduplicate_turns_across_models_and_keep_auth_routes_separate() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("usage.sqlite3");
        let db = open(&path, 123).unwrap();
        for (turn, model, method) in [
            ("turn1", "model-a", "openai-oauth"),
            ("turn1", "model-b", "openai-oauth"),
            ("turn2", "model-a", "openai-oauth"),
            ("turn1", "model-a", "openai-api-key"),
        ] {
            db.execute(
                "INSERT INTO turns VALUES(?1, ?2, 'openai', ?3, 123)",
                params![turn, model, method],
            )
            .unwrap();
        }
        let counts = method_usage_counts_at(&path).unwrap();
        assert_eq!(counts["openai-oauth"], 2);
        assert_eq!(counts["openai-api-key"], 1);
        assert_eq!(counts.len(), 2);
    }

    #[test]
    fn missing_usage_remains_unknown_and_is_not_created() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("absent.sqlite3");
        assert!(method_usage_counts_at(&path).is_err());
        assert!(!path.exists());
    }
}
